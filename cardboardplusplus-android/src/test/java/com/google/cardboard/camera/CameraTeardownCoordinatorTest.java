package com.google.cardboard.camera;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.Test;

/**
 * Deterministic JVM tests for {@link CameraTeardownCoordinator}'s 7-step
 * shutdown order, failed-join timeout deferral, retry semantics, and idempotent
 * single-close guarantees.
 */
public class CameraTeardownCoordinatorTest {

    @Test
    public void orderedSevenStepShutdownExecutesInExactSequence() {
        List<String> events = Collections.synchronizedList(new ArrayList<>());
        AtomicBoolean stoppingGate = new AtomicBoolean(false);
        CameraTeardownCoordinator coordinator = new CameraTeardownCoordinator();

        CameraTeardownCoordinator.ProducerHandle producer =
                () -> events.add("2b:closeProducer");
        CameraTeardownCoordinator.ReaderHandle reader =
                new CameraTeardownCoordinator.ReaderHandle() {
                    @Override
                    public void detachListener() {
                        assertTrue("Step 1 must flip stoppingGate before Step 2", stoppingGate.get());
                        events.add("2a:detachListener");
                    }

                    @Override
                    public void closeReader() {
                        events.add("7:closeImageReader");
                    }
                };
        AtomicBoolean cbAlive = new AtomicBoolean(true);
        CameraTeardownCoordinator.CallbackThreadHandle callbackThread =
                new CameraTeardownCoordinator.CallbackThreadHandle() {
                    @Override
                    public void cancelPendingTasks() {
                        events.add("3a:cancelCallbackTasks");
                    }

                    @Override
                    public void requestQuitSafely() {
                        events.add("3b:quitCallbackSafely");
                    }

                    @Override
                    public void requestQuitImmediate() {
                        events.add("3c:quitCallbackImmediate");
                    }

                    @Override
                    public boolean joinBounded(long timeoutMs) {
                        events.add("4a:joinCallbackThread");
                        cbAlive.set(false);
                        return true;
                    }

                    @Override
                    public boolean isAlive() {
                        return cbAlive.get();
                    }

                    @Override
                    public boolean isCurrentThread() {
                        return false;
                    }
                };
        CameraTeardownCoordinator.ConsumerHandle consumer =
                new CameraTeardownCoordinator.ConsumerHandle() {
                    @Override
                    public void onCaptureStopping() {
                        assertTrue("stoppingGate must be true in Step 1", stoppingGate.get());
                        events.add("1:markConsumerStopping");
                    }

                    @Override
                    public boolean stopAndAwaitIdle() {
                        events.add("4b:joinSenderThread");
                        events.add("5:syncInFlightPlaneReads");
                        events.add("6:closePendingImages");
                        return true;
                    }
                };

        boolean ok =
                coordinator.teardown(
                        stoppingGate, producer, reader, callbackThread, consumer, 50L);
        assertTrue("Clean teardown must return true", ok);
        assertEquals(0, coordinator.deferredCount());
        assertEquals(
                Arrays.asList(
                        "1:markConsumerStopping",
                        "2a:detachListener",
                        "2b:closeProducer",
                        "3a:cancelCallbackTasks",
                        "3b:quitCallbackSafely",
                        "3a:cancelCallbackTasks",
                        "3b:quitCallbackSafely",
                        "4a:joinCallbackThread",
                        "4b:joinSenderThread",
                        "5:syncInFlightPlaneReads",
                        "6:closePendingImages",
                        "7:closeImageReader"),
                events);
    }

    @Test
    public void callbackJoinTimeoutNeverClosesImageReaderAndRetriesCleanly() {
        CameraTeardownCoordinator coordinator = new CameraTeardownCoordinator();
        AtomicBoolean stoppingGate = new AtomicBoolean(false);
        AtomicBoolean cbAlive = new AtomicBoolean(true);
        AtomicInteger readerCloses = new AtomicInteger();
        AtomicInteger detachCalls = new AtomicInteger();

        CameraTeardownCoordinator.ReaderHandle reader =
                new CameraTeardownCoordinator.ReaderHandle() {
                    @Override
                    public void detachListener() {
                        detachCalls.incrementAndGet();
                    }

                    @Override
                    public void closeReader() {
                        readerCloses.incrementAndGet();
                    }
                };
        CameraTeardownCoordinator.CallbackThreadHandle wedgedCallback =
                new CameraTeardownCoordinator.CallbackThreadHandle() {
                    @Override
                    public void cancelPendingTasks() {}

                    @Override
                    public void requestQuitSafely() {}

                    @Override
                    public void requestQuitImmediate() {}

                    @Override
                    public boolean joinBounded(long timeoutMs) {
                        return !cbAlive.get();
                    }

                    @Override
                    public boolean isAlive() {
                        return cbAlive.get();
                    }

                    @Override
                    public boolean isCurrentThread() {
                        return false;
                    }
                };
        CameraTeardownCoordinator.ConsumerHandle idleConsumer =
                new CameraTeardownCoordinator.ConsumerHandle() {
                    @Override
                    public void onCaptureStopping() {}

                    @Override
                    public boolean stopAndAwaitIdle() {
                        return true;
                    }
                };

        boolean first =
                coordinator.teardown(
                        stoppingGate, null, reader, wedgedCallback, idleConsumer, 10L);
        assertFalse("Timed-out callback thread join must report false", first);
        assertEquals("Listener must be detached on first teardown", 1, detachCalls.get());
        assertEquals("ImageReader MUST NOT be closed while callback thread is alive",
                0, readerCloses.get());
        assertEquals(1, coordinator.deferredCount());

        // Second retry while still wedged keeps ImageReader open.
        assertFalse(coordinator.retryDeferred(10L));
        assertEquals(0, readerCloses.get());
        assertEquals(1, coordinator.deferredCount());

        // Callback thread exits; retry now closes ImageReader once.
        cbAlive.set(false);
        assertTrue(coordinator.retryDeferred(10L));
        assertEquals(1, readerCloses.get());
        assertEquals(0, coordinator.deferredCount());

        // Additional teardown/retry calls never close ImageReader a second time.
        assertTrue(coordinator.retryDeferred(10L));
        assertTrue(coordinator.teardown(stoppingGate, null, null, null, null, 10L));
        assertEquals(1, readerCloses.get());
    }

    @Test
    public void consumerTimeoutAndSelfThreadCallDeferImageReaderClose() {
        CameraTeardownCoordinator coordinator = new CameraTeardownCoordinator();
        AtomicBoolean consumerIdle = new AtomicBoolean(false);
        AtomicInteger readerCloses = new AtomicInteger();

        CameraTeardownCoordinator.ReaderHandle reader1 =
                new CameraTeardownCoordinator.ReaderHandle() {
                    @Override
                    public void detachListener() {}

                    @Override
                    public void closeReader() {
                        readerCloses.incrementAndGet();
                    }
                };
        CameraTeardownCoordinator.ConsumerHandle consumer =
                new CameraTeardownCoordinator.ConsumerHandle() {
                    @Override
                    public void onCaptureStopping() {}

                    @Override
                    public boolean stopAndAwaitIdle() {
                        return consumerIdle.get();
                    }
                };

        assertFalse(coordinator.teardown(new AtomicBoolean(), null, reader1, null, consumer, 10L));
        assertEquals("ImageReader MUST NOT close when consumer reports busy", 0, readerCloses.get());
        assertEquals(1, coordinator.deferredCount());

        // Also verify calling from inside the callback thread itself never deadlocks or closes.
        AtomicBoolean selfThreadAlive = new AtomicBoolean(true);
        AtomicInteger reader2Closes = new AtomicInteger();
        CameraTeardownCoordinator.ReaderHandle reader2 =
                new CameraTeardownCoordinator.ReaderHandle() {
                    @Override
                    public void detachListener() {}

                    @Override
                    public void closeReader() {
                        reader2Closes.incrementAndGet();
                    }
                };
        CameraTeardownCoordinator.CallbackThreadHandle selfThread =
                new CameraTeardownCoordinator.CallbackThreadHandle() {
                    @Override
                    public void cancelPendingTasks() {}

                    @Override
                    public void requestQuitSafely() {}

                    @Override
                    public void requestQuitImmediate() {}

                    @Override
                    public boolean joinBounded(long timeoutMs) {
                        throw new AssertionError("Must not block-join current thread");
                    }

                    @Override
                    public boolean isAlive() {
                        return selfThreadAlive.get();
                    }

                    @Override
                    public boolean isCurrentThread() {
                        return selfThreadAlive.get();
                    }
                };
        assertFalse(coordinator.teardown(new AtomicBoolean(), null, reader2, selfThread, null, 10L));
        assertEquals(0, reader2Closes.get());
        assertEquals(2, coordinator.deferredCount());

        // Once both finish, retry closes each ImageReader exactly once.
        consumerIdle.set(true);
        selfThreadAlive.set(false);
        assertTrue(coordinator.retryDeferred(10L));
        assertEquals(1, readerCloses.get());
        assertEquals(1, reader2Closes.get());
        assertEquals(0, coordinator.deferredCount());
    }
}
