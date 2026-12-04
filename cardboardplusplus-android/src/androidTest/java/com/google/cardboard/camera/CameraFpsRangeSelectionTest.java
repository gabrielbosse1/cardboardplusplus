package com.google.cardboard.camera;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;

import android.util.Range;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * Locks the AE target-FPS-range selection for the 30 fps hand-tracking
 * capture: prefer an exact [30,30] fixed range, else the narrowest range that
 * covers 30, else the highest upper bound. Whether a fixed [30,30] cadence is
 * the right policy in dim indoor light is a quality tradeoff that needs
 * on-device A/B; this suite pins what the code selects so any policy change
 * is explicit.
 */
@RunWith(AndroidJUnit4.class)
public class CameraFpsRangeSelectionTest {

    private static Range<Integer>[] ranges(int[]... pairs) {
        @SuppressWarnings("unchecked")
        Range<Integer>[] out = new Range[pairs.length];
        for (int i = 0; i < pairs.length; i++) {
            out[i] = new Range<>(pairs[i][0], pairs[i][1]);
        }
        return out;
    }

    @Test
    public void emptyOrNullRangeListsYieldNull() {
        assertNull(CameraController.chooseTargetFpsRange(null));
        assertEquals(0, ranges().length);
        assertNull(CameraController.chooseTargetFpsRange(ranges()));
    }

    @Test
    public void exactFixedThirtyWinsOverWiderThirtyCapRanges() {
        assertEquals("[30,30]",
                CameraController.chooseTargetFpsRange(ranges(new int[] {7, 30}, new int[] {30, 30}, new int[] {15, 30})).toString());
        assertEquals("[30,30]",
                CameraController.chooseTargetFpsRange(ranges(new int[] {30, 30}, new int[] {10, 60})).toString());
    }

    @Test
    public void highestLowerBoundWinsAmongThirtyCappedRanges() {
        assertEquals("[15,30]",
                CameraController.chooseTargetFpsRange(ranges(new int[] {7, 30}, new int[] {15, 30})).toString());
    }

    @Test
    public void narrowestCoveringRangeWinsWhenThirtyCapIsAbsent() {
        assertEquals("[20,40]",
                CameraController.chooseTargetFpsRange(ranges(new int[] {10, 60}, new int[] {20, 40})).toString());
        assertEquals("[10,60]",
                CameraController.chooseTargetFpsRange(ranges(new int[] {10, 25}, new int[] {10, 60})).toString());
    }

    @Test
    public void highestUpperBoundFallbackWhenNothingCoversThirty() {
        assertEquals("[10,20]",
                CameraController.chooseTargetFpsRange(ranges(new int[] {10, 20}, new int[] {5, 15})).toString());
        assertEquals("[24,24]",
                CameraController.chooseTargetFpsRange(ranges(new int[] {24, 24})).toString());
    }
}
