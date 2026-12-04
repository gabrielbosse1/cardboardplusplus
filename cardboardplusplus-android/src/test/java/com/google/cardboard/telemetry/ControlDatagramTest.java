package com.google.cardboard.telemetry;

import static org.junit.Assert.*;

import org.junit.Test;

/** Bridge -> phone control datagrams handled on the telemetry socket. */
public class ControlDatagramTest {

  @Test
  public void echoResponseReplaysNonceVerbatim() {
    byte[] req = {0x21, 1, 2, 3, 4, 5, 6, 7, 8};
    assertTrue(TelemetrySender.isEchoRequest(req, req.length));
    byte[] resp = TelemetrySender.echoResponse(req);
    assertEquals(9, resp.length);
    assertEquals(0x22, resp[0]);
    for (int i = 1; i < 9; i++) assertEquals(req[i], resp[i]);
  }

  @Test
  public void shortEchoIsIgnored() {
    byte[] req = {0x21, 1, 2};
    assertFalse(TelemetrySender.isEchoRequest(req, req.length));
  }

  @Test
  public void micControlRequiresMagicAndState() {
    byte[] on = {'C', 'B', 'M', 'C', 1};
    assertTrue(TelemetrySender.isMicControl(on, on.length));
    byte[] bad = {'C', 'B', 'M', 'X', 1};
    assertFalse(TelemetrySender.isMicControl(bad, bad.length));
    assertFalse(TelemetrySender.isMicControl(on, 4));
  }
}
