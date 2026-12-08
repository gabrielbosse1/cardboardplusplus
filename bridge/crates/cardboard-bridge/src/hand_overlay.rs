use crate::net::mediapipe::DetectedHand;
use crate::ovr_bones;
/// MediaPipe finger/toplogy edges over the 21 landmarks: four per finger plus
/// the wrist-to-pinky-base span. Indices reference DetectedHand.landmarks.
const CONNECTIONS: &[[usize; 2]] = &[
    [0, 1], [1, 2], [2, 3], [3, 4],
    [0, 5], [5, 6], [6, 7], [7, 8],
    [5, 9], [9, 10], [10, 11], [11, 12],
    [9, 13], [13, 14], [14, 15], [15, 16],
    [13, 17], [17, 18], [18, 19], [19, 20],
    [0, 17],
];
/// Paints every detected hand onto the camera RGBA preview: green bones along
/// CONNECTIONS plus white joint dots (MediaPipe landmarks), and blue extra
/// bones computed from the OpenVR converter (metacarpal stubs, aux).
/// Coordinates are normalized [0,1], so they scale by the frame size `w`/`h`.
pub fn draw_hands(rgba: &mut [u8], w: u32, h: u32, hands: &[DetectedHand]) {
    draw_hands_styled(rgba, w, h, hands, false);
}
/// Same skeleton, muted palette: painted on frames where no fresh detection
/// exists while the last valid one is still inside the hold window, so the
/// preview distinguishes a coasting skeleton from a live one.
pub fn draw_hands_stale(rgba: &mut [u8], w: u32, h: u32, hands: &[DetectedHand]) {
    draw_hands_styled(rgba, w, h, hands, true);
}
fn draw_hands_styled(rgba: &mut [u8], w: u32, h: u32, hands: &[DetectedHand], stale: bool) {
    let (bone_color, joint_color, extra_color) = if stale {
        ([110, 150, 125, 150], [150, 150, 150, 150], [140, 125, 95, 150])
    } else {
        ([0, 255, 120, 220], [255, 255, 255, 240], [255, 180, 0, 200])
    };
    for hand in hands {
        // Original 21 MediaPipe landmarks
        for &[a, b] in CONNECTIONS {
            let ax = (hand.landmarks[a].x * w as f32) as i32;
            let ay = (hand.landmarks[a].y * h as f32) as i32;
            let bx = (hand.landmarks[b].x * w as f32) as i32;
            let by = (hand.landmarks[b].y * h as f32) as i32;
            draw_line(rgba, w, h, ax, ay, bx, by, bone_color);
        }
        for lm in &hand.landmarks {
            let x = (lm.x * w as f32) as i32;
            let y = (lm.y * h as f32) as i32;
            draw_dot(rgba, w, h, x, y, 3, joint_color);
        }
        // Extra OpenVR bones (computed from the 21 landmarks)
        let bones = ovr_bones::compute_bones(&hand.landmarks);
        for &[a, b] in ovr_bones::EXTRA_CONNECTIONS {
            let ax = (bones[a].x * w as f32) as i32;
            let ay = (bones[a].y * h as f32) as i32;
            let bx = (bones[b].x * w as f32) as i32;
            let by = (bones[b].y * h as f32) as i32;
            draw_line(rgba, w, h, ax, ay, bx, by, extra_color);
        }
        for &idx in ovr_bones::EXTRA_BONE_INDEXES {
            let x = (bones[idx].x * w as f32) as i32;
            let y = (bones[idx].y * h as f32) as i32;
            draw_dot(rgba, w, h, x, y, 2, extra_color);
        }
    }
}
/// Bounds-checked RGBA pixel write. Out-of-frame coordinates (hands near the
/// image edge) are skipped instead of clamping.
fn put_pixel(rgba: &mut [u8], w: u32, h: u32, x: i32, y: i32, c: [u8; 4]) {
    if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
        let off = ((y as u32 * w + x as u32) * 4) as usize;
        if off + 3 < rgba.len() {
            rgba[off] = c[0];
            rgba[off + 1] = c[1];
            rgba[off + 2] = c[2];
            rgba[off + 3] = c[3];
        }
    }
}
/// Filled joint dot of radius `r` around (cx, cy) via put_pixel.
fn draw_dot(rgba: &mut [u8], w: u32, h: u32, cx: i32, cy: i32, r: i32, c: [u8; 4]) {
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= r * r {
                put_pixel(rgba, w, h, cx + dx, cy + dy, c);
            }
        }
    }
}
/// Bresenham bone segment between two landmark pixels. No std drawing
/// dependency: the bridge draws overlays with these few lines instead.
fn draw_line(rgba: &mut [u8], w: u32, h: u32, mut x0: i32, mut y0: i32, x1: i32, y1: i32, c: [u8; 4]) {
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        put_pixel(rgba, w, h, x0, y0, c);
        if x0 == x1 && y0 == y1 { break; }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::mediapipe::Landmark;

    fn flat_hand() -> DetectedHand {
        let mut lm = [Landmark { x: 0.5, y: 0.5, z: 0.0 }; 21];
        // Spread the landmarks around the frame so the draw covers pixels.
        for (i, l) in lm.iter_mut().enumerate() {
            l.x = 0.2 + 0.03 * (i as f32);
            l.y = 0.2 + 0.025 * (i as f32);
        }
        DetectedHand { landmarks: lm, world_landmarks: lm, handedness: "Left".into(), score: 0.9 }
    }

    #[test]
    fn active_and_stale_draws_differ_and_both_paint() {
        let hands = vec![flat_hand()];
        let mut live = vec![0u8; 64 * 64 * 4];
        let mut stale = vec![0u8; 64 * 64 * 4];
        draw_hands(&mut live, 64, 64, &hands);
        draw_hands_stale(&mut stale, 64, 64, &hands);
        let live_painted = live.chunks(4).filter(|p| p[3] != 0).count();
        let stale_painted = stale.chunks(4).filter(|p| p[3] != 0).count();
        assert!(live_painted > 0, "active skeleton paints pixels");
        assert!(stale_painted > 0, "stale skeleton paints pixels");
        assert_ne!(live, stale, "stale style must be distinguishable from live");
    }
}
