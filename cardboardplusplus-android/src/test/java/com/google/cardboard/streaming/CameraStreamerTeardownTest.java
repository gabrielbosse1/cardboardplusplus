package com.google.cardboard.streaming;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.Test;

/**
 * Multi-threaded JVM tests for {@link ImageStreamLifecycle} verifying lock
 * ordering, worker-join and in-flight-lock timeouts, double-stop idempotency,
 * delayed callback rejection, and GraphicBuffer lifetime across concurrent
 * start/stop cycles.
 */
public class CameraStreamerTeardownTest {

    private static final class SimulatedReader {
        final AtomicBoolean closed = new AtomicBoolean(false);
        final AtomicInteger closeCalls = new AtomicInteger();

        void close() {
            closeCalls.incrementAndGet();
            closed.set(true);
        }
    }

    private static final class SimulatedImage {
        final SimulatedReader owner;
        final AtomicInteger closeCalls = new AtomicInteger();
        final AtomicInteger planeReads = new AtomicInteger();
        final AtomicInteger illegalAccesses;

        SimulatedImage(SimulatedReader owner, AtomicInteger illegalAccesses) {
            this.owner = owner;
            this.illegalAccesses = illegalAccesses;
        }

        void readPlanes() {
            if (closeCalls.get() > 0 || (owner != null && owner.closed.get())) {
                illegalAccesses.incrementAndGet();
                throw new IllegalStateException("Read unmapped or closed Plane buffer");
            }
            planeReads.incrementAndGet();
        }

        void close() {
            int count = closeCalls.incrementAndGet();
            if (count > 1 || (owner != null && owner.closed.get())) {
                illegalAccesses.incrementAndGet();
                throw new IllegalStateException("Double-closed Image or closed after ImageReader");
            }
        }
    }

    private static final class QueueWorker implements ImageStreamLifecycle.WorkerHandle {
        private final LinkedBlockingQueue<Runnable> queue = new LinkedBlockingQueue<>();
        private final AtomicBoolean accepting = new AtomicBoolean(true);
        private final Thread thread;

        QueueWorker(String name) {
            this.thread =
                    new Thread(
                            () -> {
                                while (accepting.get() || !queue.isEmpty()) {
                                    try {
                                        Runnable r = queue.poll(5L, TimeUnit.MILLISECONDS);
                                        if (r != null) {
                                            r.run();
                                        }
                                    } catch (InterruptedException ignored) {
                                        // Exit only when accepting is cleared.
                                    }
                                }
                            },
                            name);
            this.thread.setDaemon(true);
            this.thread.start();
        }

        @Override
        public boolean post(Runnable task) {
            if (!accepting.get()) {
                return false;
            }
            return queue.offer(task);
        }

        @Override
        public void cancelPendingTasks() {
            queue.clear();
        }

        @Override
        public void requestQuitSafely() {
            accepting.set(false);
        }

        @Override
        public void requestQuitImmediate() {
            accepting.set(false);
            queue.clear();
        }

        @Override
        public boolean joinBounded(long timeoutMs) throws InterruptedException {
            if (Thread.currentThread() == thread) {
                return false;
            }
            thread.join(timeoutMs);
            return !thread.isAlive();
        }

        @Override
        public boolean isAlive() {
            return thread.isAlive();
        }
    }

    @Test
    public void workerTimeoutAndInFlightLockContentionDeferCleanupUntilSafe() throws Exception {
        AtomicInteger illegal = new AtomicInteger();
        CountDownLatch enteredSend = new CountDownLatch(1);
        CountDownLatch allowSendExit = new CountDownLatch(1);

        ImageStreamLifecycle<SimulatedImage> lifecycle =
                new ImageStreamLifecycle<>(
                        () -> new QueueWorker("TestSenderTimeout"),
                        SimulatedImage::close,
                        new ImageStreamLifecycle.FrameProcessor<SimulatedImage>() {
                            @Override
                            public boolean extractUnderImageLock(
                                    SimulatedImage image, long generation) {
                                image.readPlanes();
                                return true;
                            }

                            @Override
                            public void sendOutsideImageLock(long generation) {
                                enteredSend.countDown();
                                try {
                                    allowSendExit.await(5L, TimeUnit.SECONDS);
                                } catch (InterruptedException ie) {
                                    Thread.currentThread().interrupt();
                                }
                            }
                        });

        assertTrue(lifecycle.start(50L, null) > 0L);
        SimulatedImage firstInFlight = new SimulatedImage(null, illegal);
        assertTrue(lifecycle.offerFrame(firstInFlight, true));
        assertTrue(enteredSend.await(2L, TimeUnit.SECONDS));

        // Enqueue a second pending image while the worker is blocked in sendOutsideImageLock.
        SimulatedImage pendingWhileWedged = new SimulatedImage(null, illegal);
        assertTrue(lifecycle.offerFrame(pendingWhileWedged, true));

        // Worker join times out: stopAndAwaitIdle MUST return false and leave pending open.
        assertFalse(lifecycle.stopAndAwaitIdle(15L, 15L, null));
        assertEquals(1, lifecycle.deferredWorkerCount());
        assertEquals(1L, lifecycle.getShutdownTimeouts());
        assertEquals("Pending image must not be closed while worker is still alive",
                0, pendingWhileWedged.closeCalls.get());
        assertEquals("Restart must refuse to overlap a still-wedged worker",
                -1L, lifecycle.start(10L, null));

        // Release worker; retry stopAndAwaitIdle now joins worker and closes pending once.
        allowSendExit.countDown();
        assertTrue(lifecycle.stopAndAwaitIdle(500L, 500L, null));
        assertEquals(0, lifecycle.deferredWorkerCount());
        assertEquals(1, firstInFlight.closeCalls.get());
        assertEquals(1, pendingWhileWedged.closeCalls.get());

        // Also test inFlightImageLock contention directly (Step 5 timeout).
        assertTrue(lifecycle.start(50L, null) > 0L);
        CountDownLatch lockHeld = new CountDownLatch(1);
        CountDownLatch releaseLock = new CountDownLatch(1);
        Thread lockHolder =
                new Thread(
                        () -> {
                            lifecycle.inFlightLockForTest().lock();
                            try {
                                lockHeld.countDown();
                                releaseLock.await(5L, TimeUnit.SECONDS);
                            } catch (InterruptedException ie) {
                                Thread.currentThread().interrupt();
                            } finally {
                                lifecycle.inFlightLockForTest().unlock();
                            }
                        });
        lockHolder.start();
        assertTrue(lockHeld.await(2L, TimeUnit.SECONDS));

        // Stop worker, then hit Step 5 tryLock timeout: must return false without deadlocking.
        assertFalse(lifecycle.stopAndAwaitIdle(200L, 15L, null));
        releaseLock.countDown();
        lockHolder.join(1000L);

        assertTrue(lifecycle.stopAndAwaitIdle(200L, 200L, null));
        assertEquals(0, illegal.get());
    }

    @Test
    public void secondStopAndDelayedCallbacksNeverDoubleCloseOrReadPlanes() {
        AtomicInteger illegal = new AtomicInteger();
        ImageStreamLifecycle<SimulatedImage> lifecycle =
                new ImageStreamLifecycle<>(
                        () -> new QueueWorker("TestSenderIdempotent"),
                        SimulatedImage::close,
                        new ImageStreamLifecycle.FrameProcessor<SimulatedImage>() {
                            @Override
                            public boolean extractUnderImageLock(
                                    SimulatedImage image, long generation) {
                                image.readPlanes();
                                return true;
                            }

                            @Override
                            public void sendOutsideImageLock(long generation) {}
                        });

        assertTrue(lifecycle.start(100L, null) > 0L);

        // Step 1 marks stopping: delayed callback arriving before stopAndAwaitIdle is rejected.
        lifecycle.markStoppingAndCancelTasks();
        SimulatedImage delayedDuringStopping = new SimulatedImage(null, illegal);
        assertFalse(lifecycle.offerFrame(delayedDuringStopping, true));
        assertEquals(0, delayedDuringStopping.planeReads.get());
        assertEquals(0, delayedDuringStopping.closeCalls.get());
        delayedDuringStopping.close();

        assertTrue(lifecycle.stopAndAwaitIdle(200L, 200L, null));
        // Second stop is a safe idempotent no-op.
        assertTrue(lifecycle.stopAndAwaitIdle(200L, 200L, null));

        // Delayed callback arriving after stop is rejected without touching planes.
        SimulatedImage delayedAfterStop = new SimulatedImage(null, illegal);
        assertFalse(lifecycle.offerFrame(delayedAfterStop, true));
        assertEquals(0, delayedAfterStop.planeReads.get());
        assertEquals(0, delayedAfterStop.closeCalls.get());
        delayedAfterStop.close();

        assertEquals(0, illegal.get());
    }

    @Test
    public void concurrentStartStopCallbacksAndFrameArrivalsPreserveBufferLifetime()
            throws Exception {
        AtomicInteger illegal = new AtomicInteger();
        AtomicInteger encodedFrames = new AtomicInteger();
        List<SimulatedImage> allImages = new CopyOnWriteArrayList<>();
        List<SimulatedReader> allReaders = new CopyOnWriteArrayList<>();

        ImageStreamLifecycle<SimulatedImage> lifecycle =
                new ImageStreamLifecycle<>(
                        () -> new QueueWorker("TestSenderStress"),
                        SimulatedImage::close,
                        new ImageStreamLifecycle.FrameProcessor<SimulatedImage>() {
                            @Override
                            public boolean extractUnderImageLock(
                                    SimulatedImage image, long generation) {
                                image.readPlanes();
                                return true;
                            }

                            @Override
                            public void sendOutsideImageLock(long generation) {
                                encodedFrames.incrementAndGet();
                            }
                        });

        final int cycles = 45;
        for (int c = 0; c < cycles; c++) {
            final SimulatedReader reader = new SimulatedReader();
            allReaders.add(reader);
            final AtomicBoolean stoppingGate = new AtomicBoolean(false);
            assertTrue(lifecycle.start(500L, null) > 0L);

            Runnable producerTask =
                    () -> {
                        while (!stoppingGate.get()) {
                            SimulatedImage img = new SimulatedImage(reader, illegal);
                            allImages.add(img);
                            boolean taken = false;
                            try {
                                if (!stoppingGate.get()) {
                                    taken = lifecycle.offerFrame(img, true);
                                }
                            } finally {
                                if (!taken) {
                                    img.close();
                                }
                            }
                            Thread.yield();
                        }
                    };
            Thread p1 = new Thread(producerTask, "Producer-1-" + c);
            Thread p2 = new Thread(producerTask, "Producer-2-" + c);
            p1.start();
            p2.start();

            Thread.sleep(4L);

            // Execute ordered shutdown: 1. mark stopping -> 2/3/4. join producers ->
            // 4/5/6. stopAndAwaitIdle -> 7. close reader -> verify delayed + second stop.
            stoppingGate.set(true);
            lifecycle.markStoppingAndCancelTasks();
            p1.join(1000L);
            p2.join(1000L);
            assertFalse(p1.isAlive());
            assertFalse(p2.isAlive());

            boolean idle = lifecycle.stopAndAwaitIdle(1000L, 1000L, null);
            assertTrue("Worker and in-flight lock must quiesce cleanly", idle);
            reader.close();

            // Exercise second stop() and delayed post-stop callback on closed reader session.
            assertTrue(lifecycle.stopAndAwaitIdle(200L, 200L, null));
            SimulatedImage lateImg = new SimulatedImage(null, illegal);
            allImages.add(lateImg);
            if (!lifecycle.offerFrame(lateImg, true)) {
                lateImg.close();
            }
        }

        assertEquals("Zero unmapped buffer reads or double-closes allowed", 0, illegal.get());
        assertTrue("Concurrent stress must process frames", encodedFrames.get() > 0);
        for (SimulatedReader r : allReaders) {
            assertEquals("Every SimulatedReader must close exactly once", 1, r.closeCalls.get());
        }
        for (SimulatedImage img : allImages) {
            assertEquals("Every SimulatedImage must close exactly once", 1, img.closeCalls.get());
        }
    }
}
