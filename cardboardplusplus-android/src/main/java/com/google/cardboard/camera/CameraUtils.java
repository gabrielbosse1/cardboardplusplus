package com.google.cardboard.camera;
import android.annotation.SuppressLint;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.graphics.Rect;
import android.util.Size;
// Camera2 selection helpers; owns back-camera lookup and output-size choice for CameraController.
public final class CameraUtils {
  private CameraUtils() {}
  // Returns the back-facing camera id or null; called from CameraController.openCamera on the UI thread.
  @SuppressLint("MissingPermission")
  public static String findBackCameraId(CameraManager manager) throws CameraAccessException {
    String[] cameraIds = manager.getCameraIdList();
    for (String id : cameraIds) {
      CameraCharacteristics characteristics = manager.getCameraCharacteristics(id);
      Integer facing = characteristics.get(CameraCharacteristics.LENS_FACING);
      if (facing != null && facing == CameraCharacteristics.LENS_FACING_BACK) {
        return id;
      }
    }
    return null;
  }
  // Picks the smallest SurfaceTexture size meeting the minimums; called from CameraController.openCamera for preview.
  public static Size chooseOutputSize(
      StreamConfigurationMap map, int minWidth, int minHeight) {
    Size best = null;
    if (map != null) {
      Size[] outputSizes = map.getOutputSizes(android.graphics.SurfaceTexture.class);
      if (outputSizes != null) {
        for (Size size : outputSizes) {
          if (size.getWidth() >= minWidth && size.getHeight() >= minHeight) {
            if (best == null
                || (long) size.getWidth() * size.getHeight()
                    < (long) best.getWidth() * best.getHeight()) {
              best = size;
            }
          }
        }
      }
    }
    return best != null ? best : new Size(minWidth, minHeight);
  }
  /**
   * Map Camera2 LENS_INTRINSIC_CALIBRATION [fx,fy,cx,cy,skew], expressed in
   * pre-correction active-array pixels, through the centered aspect crop and
   * resize used by CameraStreamer. Returns fx,fy,cx,cy,skew for the JPEG pixels.
   * No guessed focal length is returned when factory calibration is absent.
   */
  public static float[] intrinsicsForStreamAndJpeg(
      CameraCharacteristics chars, int streamW, int streamH, int jpegW, int jpegH) {
    if (chars == null || streamW <= 0 || streamH <= 0 || jpegW <= 0 || jpegH <= 0) return null;
    float[] k = chars.get(CameraCharacteristics.LENS_INTRINSIC_CALIBRATION);
    Rect active = chars.get(CameraCharacteristics.SENSOR_INFO_PRE_CORRECTION_ACTIVE_ARRAY_SIZE);
    if (active == null) active = chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE);
    return mapIntrinsicsToJpeg(k, active, streamW, streamH, jpegW, jpegH);
  }

  public static float[] mapIntrinsicsToJpeg(
      float[] k, Rect active, int streamW, int streamH, int jpegW, int jpegH) {
    if (k == null || k.length < 5 || active == null || streamW <= 0 || streamH <= 0
        || jpegW <= 0 || jpegH <= 0 || active.width() <= 0 || active.height() <= 0) return null;
    for (int i = 0; i < 5; i++) if (!Float.isFinite(k[i])) return null;
    if (k[0] <= 0 || k[1] <= 0) return null;
    double targetAspect = (double) streamW / streamH;
    double cropW = active.width(), cropH = active.height();
    // Camera2 K uses the active-array rectangle's own origin (0,0), even
    // when Rect.left/top are nonzero in full pixel-array coordinates.
    double left = 0, top = 0;
    if (cropW / cropH > targetAspect) {
      double keptW = cropH * targetAspect;
      left += (cropW - keptW) * 0.5;
      cropW = keptW;
    } else {
      double keptH = cropW / targetAspect;
      top += (cropH - keptH) * 0.5;
      cropH = keptH;
    }
    double sx = (double) jpegW / cropW, sy = (double) jpegH / cropH;
    return new float[] {(float)(k[0] * sx), (float)(k[1] * sy),
        (float)((k[2] - left) * sx), (float)((k[3] - top) * sy), (float)(k[4] * sx)};
  }

  // Picks the smallest YUV_420_888 size meeting the minimums; called from CameraController.openCamera for streaming.
  public static Size chooseYuvOutputSize(
      StreamConfigurationMap map, int minWidth, int minHeight) {
    Size best = null;
    if (map != null) {
      Size[] outputSizes = map.getOutputSizes(android.graphics.ImageFormat.YUV_420_888);
      if (outputSizes != null) {
        for (Size size : outputSizes) {
          if (size.getWidth() >= minWidth && size.getHeight() >= minHeight) {
            if (best == null
                || (long) size.getWidth() * size.getHeight()
                    < (long) best.getWidth() * best.getHeight()) {
              best = size;
            }
          }
        }
      }
    }
    return best != null ? best : new Size(minWidth, minHeight);
  }
}
