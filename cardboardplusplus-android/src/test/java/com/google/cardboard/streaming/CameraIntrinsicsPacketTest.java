package com.google.cardboard.streaming;

import static org.junit.Assert.*;
import com.google.cardboard.core.AppConstants;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import org.junit.Test;

public class CameraIntrinsicsPacketTest {
    @Test public void writesTheSevenFloatLittleEndianWireRecord() {
        byte[] packet = CameraStreamer.encodeIntrinsicsPacket(
                new float[] {256, 192, 180, 179, 127.5f, 95.5f, 0.25f});
        assertEquals(29, packet.length);
        assertEquals(AppConstants.TELEMETRY_TAG_CAMERA_INTRINSICS, packet[0]);
        ByteBuffer b = ByteBuffer.wrap(packet).order(ByteOrder.LITTLE_ENDIAN);
        b.get();
        assertArrayEquals(new float[] {256, 192, 180, 179, 127.5f, 95.5f, 0.25f},
                new float[] {b.getFloat(), b.getFloat(), b.getFloat(), b.getFloat(), b.getFloat(), b.getFloat(), b.getFloat()}, 0);
    }

    @Test public void rejectsWrongFieldCount() {
        assertEquals(0, CameraStreamer.encodeIntrinsicsPacket(new float[] {1}).length);
    }
}
