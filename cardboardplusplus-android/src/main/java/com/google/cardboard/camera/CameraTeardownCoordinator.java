package com.google.cardboard.camera;

import java.util.ArrayList;
import java.util.Iterator;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Executes the ordered 7-step camera {@code ImageReader} shutdown contract and
 * retains deferred teardown entries whenever a callback thread, consumer worker
 * thread, or in-flight {@code Plane}/DirectByteBuffer lock fails to quiesce
 * within the join deadline.
 *
 * <p>Ordered shutdown steps:
 * <ol>
 *   <li>Mark capture/streaming stopping so new callbacks exit early.
 *   <li>Detach {@code ImageReader} listener and close capture producers.
 *   <li>Stop scheduling new work and drain/cancel pending handler tasks.
 *   <li>Join callback and sender threads (never proceed to Step 7 on timeout).
 *   <li>Synchronize with and finish in-flight {@code Plane}/DirectByteBuffer reads.
 *   <li>Close pending {@code Image} objects.
 *   <li>Close {@code ImageReader} at most once, only after Steps 4-6 succeed.
 * </ol>
 */
final class CameraTeardownCoordinator {

    interface ProducerHandle {
        void closeProducer();
    }

    interface CallbackThreadHandle {
        void cancelPendingTasks();

        void requestQuitSafely();

        void requestQuitImmediate();

        boolean joinBounded(long timeoutMs) throws InterruptedException;

        boolean isAlive();

        boolean isCurrentThread();
    }

    interface ReaderHandle {
        void detachListener();

        void closeReader();
    }

    interface ConsumerHandle {
        void onCaptureStopping();

        boolean stopAndAwaitIdle();
    }

    private static final class OnceReaderHandle {
        private final ReaderHandle delegate;
        private final AtomicBoolean closed = new AtomicBoolean(false);

        OnceReaderHandle(ReaderHandle delegate) {
            this.delegate = delegate;
        }

        void detachListener() {
            if (delegate != null && !closed.get()) {
                delegate.detachListener();
            }
        }

        void closeOnce() {
            if (delegate != null && closed.compareAndSet(false, true)) {
                delegate.closeReader();
            }
        }

        boolean isClosedOrNull() {
            return delegate == null || closed.get();
        }
    }

    private static final class DeferredTeardown {
        final CallbackThreadHandle callbackThread;
        final ConsumerHandle consumer;
        final OnceReaderHandle reader;

        DeferredTeardown(
                CallbackThreadHandle callbackThread,
                ConsumerHandle consumer,
                OnceReaderHandle reader) {
            this.callbackThread = callbackThread;
            this.consumer = consumer;
            this.reader = reader;
        }
    }

    private final List<DeferredTeardown> deferredEntries = new ArrayList<>();

    synchronized boolean teardown(
            AtomicBoolean stoppingGate,
            ProducerHandle producer,
            ReaderHandle reader,
            CallbackThreadHandle callbackThread,
            ConsumerHandle consumer,
            long joinTimeoutMs) {
        boolean priorCleared = retryDeferred(joinTimeoutMs);

        // Step 1: mark stopping so new ImageReader and consumer callbacks exit early.
        if (stoppingGate != null) {
            stoppingGate.set(true);
        }
        if (consumer != null) {
            consumer.onCaptureStopping();
        }

        OnceReaderHandle onceReader = new OnceReaderHandle(reader);

        // Step 2: detach ImageReader listener and close upstream capture producer.
        onceReader.detachListener();
        if (producer != null) {
            producer.closeProducer();
        }

        // Step 3: stop scheduling new work and cancel pending callback-handler tasks.
        if (callbackThread != null) {
            callbackThread.cancelPendingTasks();
            callbackThread.requestQuitSafely();
        }

        // Step 4 (callback side): join callback thread with bounded retry.
        boolean callbackIdle = joinCallbackWithRetry(callbackThread, joinTimeoutMs);

        // Steps 4 (sender side), 5 (in-flight Plane lock), and 6 (pending Image close).
        boolean consumerIdle = (consumer == null) || consumer.stopAndAwaitIdle();

        // Step 7: close ImageReader ONLY when both callback and consumer are proven idle.
        if (callbackIdle && consumerIdle) {
            onceReader.closeOnce();
            return priorCleared;
        }

        if (!onceReader.isClosedOrNull()
                || (callbackThread != null && callbackThread.isAlive())
                || !consumerIdle) {
            deferredEntries.add(new DeferredTeardown(callbackThread, consumer, onceReader));
        }
        return false;
    }

    synchronized boolean retryDeferred(long joinTimeoutMs) {
        boolean allCleared = true;
        Iterator<DeferredTeardown> it = deferredEntries.iterator();
        while (it.hasNext()) {
            DeferredTeardown entry = it.next();
            boolean cbIdle = joinCallbackWithRetry(entry.callbackThread, joinTimeoutMs);
            boolean consIdle = (entry.consumer == null) || entry.consumer.stopAndAwaitIdle();
            if (cbIdle && consIdle) {
                entry.reader.closeOnce();
                it.remove();
            } else {
                allCleared = false;
            }
        }
        return allCleared;
    }

    synchronized int deferredCount() {
        return deferredEntries.size();
    }

    static boolean joinCallbackWithRetry(CallbackThreadHandle thread, long totalTimeoutMs) {
        if (thread == null || !thread.isAlive()) {
            return true;
        }
        if (thread.isCurrentThread()) {
            thread.cancelPendingTasks();
            thread.requestQuitSafely();
            return false;
        }
        long budgetMs = Math.max(2L, totalTimeoutMs);
        long firstWaitMs = Math.max(1L, (budgetMs * 2L) / 3L);
        long retryWaitMs = Math.max(1L, budgetMs - firstWaitMs);
        boolean interrupted = false;
        try {
            thread.cancelPendingTasks();
            thread.requestQuitSafely();
            try {
                thread.joinBounded(firstWaitMs);
            } catch (InterruptedException ie) {
                interrupted = true;
            }
            if (thread.isAlive() && !interrupted) {
                thread.cancelPendingTasks();
                thread.requestQuitImmediate();
                try {
                    thread.joinBounded(retryWaitMs);
                } catch (InterruptedException ie) {
                    interrupted = true;
                }
            }
        } finally {
            if (interrupted) {
                Thread.currentThread().interrupt();
            }
        }
        return !thread.isAlive();
    }
}
