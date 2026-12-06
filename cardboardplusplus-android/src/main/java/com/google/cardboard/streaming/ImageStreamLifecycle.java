package com.google.cardboard.streaming;

import java.util.ArrayList;
import java.util.Iterator;
import java.util.List;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.locks.ReentrantLock;

/**
 * Latest-frame handoff queue and bounded shutdown state machine for
 * {@link CameraStreamer}.
 *
 * <p>Lock ordering (strict partial order from outer to inner):
 * <ol>
 *   <li>{@code lifecycleLock}: serializes {@link #start}, {@link #stopAndAwaitIdle},
 *       and deferred worker reaping. Never acquired by {@link #offerFrame} or the
 *       worker thread.
 *   <li>{@code inFlightImageLock}: brackets every {@code Plane}/DirectByteBuffer
 *       read and every {@code Image.close()} (in-flight frame extraction, displaced
 *       unencoded frame replacement, and shutdown pending-image drain). Acquired via
 *       bounded {@code tryLock} during Step 5 of shutdown after worker threads join.
 *   <li>{@code stateLock}: leaf lock guarding {@code acceptingFrames},
 *       {@code pendingImage}, {@code drainScheduled}, {@code generation}, and worker
 *       task posting or cancellation. Never blocks, never invokes image close while
 *       held, and never acquires any other lock.
 * </ol>
 */
final class ImageStreamLifecycle<I> {

    interface WorkerHandle {
        boolean post(Runnable task);

        void cancelPendingTasks();

        void requestQuitSafely();

        void requestQuitImmediate();

        boolean joinBounded(long timeoutMs) throws InterruptedException;

        boolean isAlive();
    }

    interface WorkerFactory {
        WorkerHandle startNewWorker();
    }

    interface ImageCloser<I> {
        void closeSafely(I image);
    }

    interface FrameProcessor<I> {
        /**
         * Runs inside {@code inFlightImageLock} before {@code image} is closed.
         *
         * @return {@code true} if extraction succeeded and {@link #sendOutsideImageLock}
         *     should run after {@code image} is closed and {@code inFlightImageLock} is
         *     released.
         */
        boolean extractUnderImageLock(I image, long generation);

        /** Runs outside {@code inFlightImageLock} after {@code image} has been closed. */
        void sendOutsideImageLock(long generation);
    }

    private final Object lifecycleLock = new Object();
    private final ReentrantLock inFlightImageLock = new ReentrantLock();
    private final Object stateLock = new Object();

    private final WorkerFactory workerFactory;
    private final ImageCloser<I> imageCloser;
    private final FrameProcessor<I> frameProcessor;
    private final List<WorkerHandle> deferredWorkers = new ArrayList<>();

    private final AtomicLong framesAccepted = new AtomicLong();
    private final AtomicLong staleFramesReplaced = new AtomicLong();
    private final AtomicLong shutdownTimeouts = new AtomicLong();

    private WorkerHandle activeWorker;
    private I pendingImage;
    private boolean acceptingFrames = false;
    private boolean drainScheduled = false;
    private long generation = 0L;

    private final Runnable drainRunnable = this::drainLatestLoop;

    ImageStreamLifecycle(
            WorkerFactory workerFactory,
            ImageCloser<I> imageCloser,
            FrameProcessor<I> frameProcessor) {
        this.workerFactory = workerFactory;
        this.imageCloser = imageCloser;
        this.frameProcessor = frameProcessor;
    }

    /**
     * Starts a new streaming generation if not already active and no previous
     * worker thread or in-flight buffer lock remains wedged.
     *
     * @return the started generation id, or {@code -1L} if already running or a
     *     previous wedged worker has not yet exited.
     */
    long start(long reapTimeoutMs, Runnable afterWorkerStartedHook) {
        synchronized (lifecycleLock) {
            synchronized (stateLock) {
                if (acceptingFrames && activeWorker != null) {
                    return -1L;
                }
            }
            if (!reapDeferredLocked(reapTimeoutMs, reapTimeoutMs)) {
                return -1L;
            }
            WorkerHandle started = workerFactory.startNewWorker();
            long gen;
            synchronized (stateLock) {
                generation++;
                gen = generation;
                activeWorker = started;
                acceptingFrames = true;
                drainScheduled = false;
            }
            if (afterWorkerStartedHook != null) {
                afterWorkerStartedHook.run();
            }
            return gen;
        }
    }

    /**
     * Step 1 and Step 3 gate: marks the stream as stopping so new
     * {@link #offerFrame} calls exit immediately and cancels queued worker tasks.
     * Uses only {@code stateLock} so callers never block behind {@code lifecycleLock}.
     */
    void markStoppingAndCancelTasks() {
        synchronized (stateLock) {
            acceptingFrames = false;
            drainScheduled = false;
            if (activeWorker != null) {
                activeWorker.cancelPendingTasks();
            }
        }
    }

    /**
     * Executes Steps 1, 3, 4, 5, and 6 for the streamer side of teardown:
     * marks stopping, cancels queued tasks, runs {@code stopTransportHook}, joins
     * worker threads with quit retry, acquires {@code inFlightImageLock} with a
     * bounded timeout, and closes any pending unencoded image.
     *
     * @return {@code true} only when all worker threads have exited, in-flight
     *     plane reads have completed, and pending images are closed.
     */
    boolean stopAndAwaitIdle(
            long joinTimeoutMs, long lockTimeoutMs, Runnable stopTransportHook) {
        synchronized (lifecycleLock) {
            WorkerHandle workerToJoin;
            synchronized (stateLock) {
                acceptingFrames = false;
                generation++;
                drainScheduled = false;
                workerToJoin = activeWorker;
                activeWorker = null;
                if (workerToJoin != null) {
                    workerToJoin.cancelPendingTasks();
                    workerToJoin.requestQuitSafely();
                }
            }

            if (stopTransportHook != null) {
                stopTransportHook.run();
            }

            if (workerToJoin != null) {
                deferredWorkers.add(workerToJoin);
            }

            boolean ok = reapDeferredLocked(joinTimeoutMs, lockTimeoutMs);
            if (!ok) {
                shutdownTimeouts.incrementAndGet();
            }
            return ok;
        }
    }

    private boolean reapDeferredLocked(long joinTimeoutMs, long lockTimeoutMs) {
        boolean allJoined = true;
        Iterator<WorkerHandle> it = deferredWorkers.iterator();
        while (it.hasNext()) {
            WorkerHandle w = it.next();
            if (joinWorkerWithRetry(w, joinTimeoutMs)) {
                it.remove();
            } else {
                allJoined = false;
            }
        }
        if (!allJoined) {
            return false;
        }

        boolean locked = false;
        try {
            locked = inFlightImageLock.tryLock(Math.max(1L, lockTimeoutMs), TimeUnit.MILLISECONDS);
        } catch (InterruptedException ie) {
            Thread.currentThread().interrupt();
            return false;
        }
        if (!locked) {
            return false;
        }
        try {
            I leftover;
            synchronized (stateLock) {
                leftover = pendingImage;
                pendingImage = null;
                drainScheduled = false;
            }
            if (leftover != null) {
                imageCloser.closeSafely(leftover);
            }
            return true;
        } finally {
            inFlightImageLock.unlock();
        }
    }

    static boolean joinWorkerWithRetry(WorkerHandle worker, long totalTimeoutMs) {
        if (worker == null || !worker.isAlive()) {
            return true;
        }
        long budgetMs = Math.max(2L, totalTimeoutMs);
        long firstWaitMs = Math.max(1L, (budgetMs * 2L) / 3L);
        long retryWaitMs = Math.max(1L, budgetMs - firstWaitMs);
        boolean interrupted = false;
        try {
            worker.cancelPendingTasks();
            worker.requestQuitSafely();
            try {
                worker.joinBounded(firstWaitMs);
            } catch (InterruptedException ie) {
                interrupted = true;
            }
            if (worker.isAlive() && !interrupted) {
                worker.cancelPendingTasks();
                worker.requestQuitImmediate();
                try {
                    worker.joinBounded(retryWaitMs);
                } catch (InterruptedException ie) {
                    interrupted = true;
                }
            }
        } finally {
            if (interrupted) {
                Thread.currentThread().interrupt();
            }
        }
        return !worker.isAlive();
    }

    /**
     * Offers {@code image} for latest-frame-wins processing if streaming is active
     * and {@code gateOpen} permits delivery.
     *
     * @return {@code true} if ownership of {@code image} was accepted (it will be
     *     closed exactly once by this lifecycle); {@code false} if rejected without
     *     reading planes so the caller must close {@code image}.
     */
    boolean offerFrame(I image, boolean gateOpen) {
        if (image == null || !gateOpen) {
            return false;
        }
        I displaced = null;
        boolean accepted = false;
        synchronized (stateLock) {
            if (!acceptingFrames || activeWorker == null) {
                return false;
            }
            displaced = pendingImage;
            pendingImage = image;
            if (!drainScheduled) {
                if (activeWorker.post(drainRunnable)) {
                    drainScheduled = true;
                    accepted = true;
                } else {
                    pendingImage = null;
                    acceptingFrames = false;
                    accepted = false;
                }
            } else {
                accepted = true;
            }
        }

        if (displaced != null) {
            staleFramesReplaced.incrementAndGet();
            inFlightImageLock.lock();
            try {
                imageCloser.closeSafely(displaced);
            } finally {
                inFlightImageLock.unlock();
            }
        }
        if (accepted) {
            framesAccepted.incrementAndGet();
        }
        return accepted;
    }

    private void drainLatestLoop() {
        try {
            while (true) {
                I img;
                long gen;
                synchronized (stateLock) {
                    if (!acceptingFrames) {
                        break;
                    }
                    img = pendingImage;
                    pendingImage = null;
                    gen = generation;
                }
                if (img == null) {
                    break;
                }

                boolean extracted = false;
                inFlightImageLock.lock();
                try {
                    if (isGenerationActive(gen)) {
                        extracted = frameProcessor.extractUnderImageLock(img, gen);
                    }
                } finally {
                    try {
                        imageCloser.closeSafely(img);
                    } finally {
                        inFlightImageLock.unlock();
                    }
                }

                if (extracted && isGenerationActive(gen)) {
                    frameProcessor.sendOutsideImageLock(gen);
                }
            }
        } finally {
            I orphaned = null;
            synchronized (stateLock) {
                drainScheduled = false;
                if (acceptingFrames && pendingImage != null && activeWorker != null) {
                    if (activeWorker.post(drainRunnable)) {
                        drainScheduled = true;
                    } else {
                        orphaned = pendingImage;
                        pendingImage = null;
                        acceptingFrames = false;
                    }
                }
            }
            if (orphaned != null) {
                inFlightImageLock.lock();
                try {
                    imageCloser.closeSafely(orphaned);
                } finally {
                    inFlightImageLock.unlock();
                }
            }
        }
    }

    boolean isGenerationActive(long expectedGeneration) {
        synchronized (stateLock) {
            return acceptingFrames && generation == expectedGeneration;
        }
    }

    boolean isAcceptingFrames() {
        synchronized (stateLock) {
            return acceptingFrames;
        }
    }

    long currentGeneration() {
        synchronized (stateLock) {
            return generation;
        }
    }

    ReentrantLock inFlightLockForTest() {
        return inFlightImageLock;
    }

    int deferredWorkerCount() {
        synchronized (lifecycleLock) {
            return deferredWorkers.size();
        }
    }

    long getFramesAccepted() {
        return framesAccepted.get();
    }

    long getStaleFramesReplaced() {
        return staleFramesReplaced.get();
    }

    long getShutdownTimeouts() {
        return shutdownTimeouts.get();
    }
}
