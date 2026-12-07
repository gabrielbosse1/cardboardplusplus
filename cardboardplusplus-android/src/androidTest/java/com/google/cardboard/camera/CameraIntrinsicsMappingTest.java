package com.google.cardboard.camera;

import static org.junit.Assert.*;
import android.graphics.Rect;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import org.junit.Test;
import org.junit.runner.RunWith;

@RunWith(AndroidJUnit4.class)
public class CameraIntrinsicsMappingTest {
    @Test public void scalesFactoryKToDownscaledJpeg() {
        float[] k = CameraUtils.mapIntrinsicsToJpeg(
                new float[] {2000, 1980, 2000, 1500, 20}, new Rect(0, 0, 4000, 3000),
                640, 480, 256, 192);
        assertNotNull(k);
        assertArrayEquals(new float[] {128, 126.72f, 128, 96, 1.28f}, k, 0.01f);
        float[] offsetArray = CameraUtils.mapIntrinsicsToJpeg(
                new float[] {2000, 1980, 2000, 1500, 20}, new Rect(100, 200, 4100, 3200),
                640, 480, 256, 192);
        assertArrayEquals("K is relative to the active-array rectangle origin", k, offsetArray, 0.01f);
    }

    @Test public void appliesCenteredAspectCropBeforeScaling() {
        float[] k = CameraUtils.mapIntrinsicsToJpeg(
                new float[] {2000, 2000, 2000, 1500, 0}, new Rect(0, 0, 4000, 3000),
                640, 360, 256, 144);
        assertNotNull(k);
        assertArrayEquals(new float[] {128, 128, 128, 72, 0}, k, 0.01f);
    }

    @Test public void refusesMissingOrInvalidCameraCalibration() {
        Rect active = new Rect(0, 0, 4000, 3000);
        assertNull(CameraUtils.mapIntrinsicsToJpeg(null, active, 640, 480, 256, 192));
        assertNull(CameraUtils.mapIntrinsicsToJpeg(
                new float[] {0, 2000, 2000, 1500, 0}, active, 640, 480, 256, 192));
    }
}
