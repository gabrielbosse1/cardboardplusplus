//! UI-independent view models for the audio section of the hub: device
//! choices, quality presets, formatted diagnostics and time charts. Kept in
//! the library (not in main.rs) so every rule here is unit-tested without a
//! window. Labels that need translation are passed as keys; the Slint side
//! owns the language.
use crate::audio::devices::{CaptureStatus, OutputDevice};
use crate::audio::Quality;
use crate::net_monitor::{NetMetricsSnapshot, HISTORY_LEN};

/// One finite choice for a dropdown. `id` is what the backend persists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub enabled: bool,
}

/// Output-device choices: entry 0 follows the system default (id ""), then
/// each present device. A persisted selection that is not present is kept as
/// a disabled entry so the UI can explain it instead of showing another
/// device as selected. Returns (choices, selected index, selection missing).
pub fn output_choices(outputs: &[OutputDevice], selected: &str) -> (Vec<Choice>, i32, bool) {
    let default_name = outputs.iter().find(|d| d.is_default).map(|d| d.name.clone()).unwrap_or_default();
    let mut list = vec![Choice { id: String::new(), label: String::new(), detail: default_name, enabled: true }];
    list.extend(outputs.iter().map(|d| Choice { id: d.id.clone(), label: d.name.clone(), detail: String::new(), enabled: true }));
    if selected.is_empty() {
        return (list, 0, false);
    }
    if let Some(i) = list.iter().position(|c| c.id == selected) {
        return (list, i as i32, false);
    }
    list.push(Choice { id: selected.to_string(), label: String::new(), detail: selected.to_string(), enabled: false });
    let i = list.len() as i32 - 1;
    (list, i, true)
}

/// Quality presets labelled by what they are (bitrate), lowest first.
/// `detail` carries the persisted key for the Slint side to name.
pub fn quality_choices(current: &str) -> (Vec<Choice>, i32) {
    let list: Vec<Choice> = Quality::ALL
        .iter()
        .map(|q| Choice {
            id: q.as_str().to_string(),
            label: format!("{} kbps", q.downlink_bitrate() / 1000),
            detail: q.as_str().to_string(),
            enabled: true,
        })
        .collect();
    let idx = list.iter().position(|c| c.id == current).map_or(-1, |i| i as i32);
    (list, idx)
}

/// Kilobit-per-second value with an automatic unit (kbps below 1 Mbps).
pub fn fmt_rate(kbps: Option<f32>) -> String {
    match kbps {
        None => "—".into(),
        Some(v) if v >= 1000.0 => format!("{:.1} Mbps", v / 1000.0),
        Some(v) => format!("{:.0} kbps", v),
    }
}

pub fn fmt_ms(v: Option<f32>) -> String {
    v.map_or_else(|| "—".into(), |v| format!("{:.0} ms", v))
}

pub fn fmt_pct(v: Option<f32>) -> String {
    v.map_or_else(|| "—".into(), |v| format!("{:.1}%", v))
}

/// Capture line for the UI, e.g. "Speakers (Realtek) · 64 kbps · WASAPI".
pub fn capture_line(c: &CaptureStatus) -> String {
    if c.endpoint_name.is_empty() {
        return String::new();
    }
    let mut parts = vec![c.endpoint_name.clone()];
    if c.bitrate_applied_bps > 0 {
        parts.push(format!("{} kbps Opus", c.bitrate_applied_bps / 1000));
    }
    match c.backend {
        "wasapi-loopback" => parts.push("WASAPI loopback".into()),
        "pulse-monitor" => parts.push("PulseAudio monitor".into()),
        _ => {}
    }
    parts.join(" · ")
}

/// Colour role of a series (mapped to theme colours in Slint).
pub mod tone {
    pub const ACCENT: i32 = 0;
    pub const OK: i32 = 1;
    pub const WARN: i32 = 2;
    pub const ERR: i32 = 3;
    pub const MUTED: i32 = 4;
}

/// Value domain of a chart (how the axis is labelled).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Kbps,
    Ms,
    Count,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    /// Translation key of the legend label.
    pub key: &'static str,
    pub tone: i32,
    /// SVG path in a `VIEW_W` x `VIEW_H` viewbox; empty when no data.
    pub commands: String,
    /// Formatted latest value ("—" without data).
    pub latest: String,
    /// One formatted value per bin, for hover read-outs.
    pub values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chart {
    /// Translation key of the title.
    pub key: &'static str,
    pub unit: Unit,
    pub y_max_label: String,
    pub y_mid_label: String,
    pub series: Vec<Series>,
    /// True when no series has any data in the window.
    pub empty: bool,
}

pub const VIEW_W: f32 = 120.0;
pub const VIEW_H: f32 = 100.0;

/// Smallest "nice" number (1, 2, 2.5, 5 × 10^n) at or above `v`; the
/// minimum keeps flat-zero series on a sensible axis.
pub fn nice_ceiling(v: f32, minimum: f32) -> f32 {
    let v = if v.is_finite() { v.max(minimum) } else { minimum };
    // powi keeps whole powers of ten exact (powf may return 99.99999).
    let exp = v.log10().floor() as i32;
    let base = 10f32.powi(exp);
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if m * base >= v * 0.999_9 {
            return m * base;
        }
    }
    10.0 * base
}

fn fmt_axis(v: f32, unit: Unit) -> String {
    match unit {
        Unit::Kbps if v >= 1000.0 => {
            let m = v / 1000.0;
            if (m - m.round()).abs() < 0.05 { format!("{:.0} Mbps", m) } else { format!("{:.1} Mbps", m) }
        }
        Unit::Kbps => format!("{:.0} kbps", v),
        Unit::Ms => format!("{:.0} ms", v),
        Unit::Count if v < 10.0 && (v - v.round()).abs() > 0.01 => format!("{:.1}", v),
        Unit::Count => format!("{:.0}", v),
    }
}

fn fmt_value(v: Option<f32>, unit: Unit) -> String {
    match unit {
        Unit::Kbps => fmt_rate(v),
        Unit::Ms => fmt_ms(v),
        Unit::Count => v.map_or_else(|| "—".into(), |v| format!("{:.0}", v)),
    }
}

/// Polyline over the bins; a `None` breaks the line (a new `M`), and an
/// isolated point becomes a short tick so it is visible.
pub fn path(values: &[Option<f32>], y_max: f32) -> String {
    let n = values.len().max(2) as f32;
    let step = VIEW_W / (n - 1.0);
    let mut out = String::new();
    let mut run: Vec<(f32, f32)> = Vec::new();
    let flush = |run: &mut Vec<(f32, f32)>, out: &mut String| {
        match run.len() {
            0 => {}
            1 => {
                let (x, y) = run[0];
                out.push_str(&format!("M {:.2} {:.2} L {:.2} {:.2} ", (x - 0.4).max(0.0), y, (x + 0.4).min(VIEW_W), y));
            }
            _ => {
                for (i, (x, y)) in run.iter().enumerate() {
                    out.push_str(&format!("{} {:.2} {:.2} ", if i == 0 { "M" } else { "L" }, x, y));
                }
            }
        }
        run.clear();
    };
    for (i, v) in values.iter().enumerate() {
        match v.filter(|v| v.is_finite() && *v >= 0.0) {
            Some(v) => {
                let y = VIEW_H - (v / y_max).clamp(0.0, 1.0) * VIEW_H;
                run.push((i as f32 * step, y));
            }
            None => flush(&mut run, &mut out),
        }
    }
    flush(&mut run, &mut out);
    out.trim_end().to_string()
}

fn chart(key: &'static str, unit: Unit, minimum: f32, series: Vec<(&'static str, i32, &[Option<f32>])>) -> Chart {
    let peak = series.iter().flat_map(|(_, _, v)| v.iter().flatten()).copied().filter(|v| v.is_finite()).fold(0.0f32, f32::max);
    let y_max = nice_ceiling(peak, minimum);
    let empty = series.iter().all(|(_, _, v)| v.iter().all(Option::is_none));
    Chart {
        key,
        unit,
        y_max_label: fmt_axis(y_max, unit),
        y_mid_label: fmt_axis(y_max / 2.0, unit),
        series: series
            .into_iter()
            .map(|(key, tone, values)| Series {
                key,
                tone,
                commands: path(values, y_max),
                latest: fmt_value(values.last().copied().flatten(), unit),
                values: values.iter().map(|v| fmt_value(*v, unit)).collect(),
            })
            .collect(),
        empty,
    }
}

/// The four monitor charts, all on the same 120 s time axis.
pub fn network_charts(m: &NetMetricsSnapshot) -> Vec<Chart> {
    let fit = |v: &Vec<Option<f32>>| -> Vec<Option<f32>> {
        let mut out = vec![None; HISTORY_LEN.saturating_sub(v.len())];
        out.extend(v.iter().rev().take(HISTORY_LEN).rev().copied());
        out
    };
    let (video, budget, audio) = (fit(&m.hist_video), fit(&m.hist_budget), fit(&m.hist_tx_audio));
    let (mic, cam) = (fit(&m.hist_rx_mic), fit(&m.hist_rx_camera));
    let (rtt, jitter) = (fit(&m.hist_rtt), fit(&m.hist_jitter));
    let (loss, underruns, stalls) = (fit(&m.hist_loss_events), fit(&m.hist_underruns), fit(&m.hist_stalls));
    vec![
        chart("sent", Unit::Kbps, 100.0, vec![("video", tone::ACCENT, &video), ("budget", tone::MUTED, &budget), ("audio", tone::OK, &audio)]),
        chart("received", Unit::Kbps, 50.0, vec![("mic", tone::OK, &mic), ("camera", tone::ACCENT, &cam)]),
        chart("latency", Unit::Ms, 20.0, vec![("rtt", tone::WARN, &rtt), ("jitter", tone::MUTED, &jitter)]),
        chart("health", Unit::Count, 5.0, vec![("loss", tone::ERR, &loss), ("underruns", tone::WARN, &underruns), ("stalls", tone::ACCENT, &stalls)]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str, default: bool) -> OutputDevice {
        OutputDevice { id: id.into(), name: name.into(), is_default: default }
    }

    #[test]
    fn output_choices_follow_default_select_and_report_missing() {
        let outs = vec![dev("a", "Speakers", true), dev("b", "Headset", false)];
        let (list, idx, missing) = output_choices(&outs, "");
        assert_eq!((idx, missing), (0, false));
        assert_eq!(list[0].detail, "Speakers", "default entry names the current default");
        assert_eq!(list.len(), 3);
        let (_, idx, missing) = output_choices(&outs, "b");
        assert_eq!((idx, missing), (2, false));
        let (list, idx, missing) = output_choices(&outs, "gone");
        assert!(missing);
        assert_eq!(idx, 3);
        assert!(!list[3].enabled, "a vanished device is shown but cannot be picked");
        assert_eq!(list[3].detail, "gone");
        let (list, idx, _) = output_choices(&[], "");
        assert_eq!((list.len(), idx), (1, 0));
        assert_eq!(list[0].detail, "");
    }

    #[test]
    fn quality_choices_are_labelled_by_bitrate() {
        let (list, idx) = quality_choices("auto");
        let labels: Vec<_> = list.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["32 kbps", "64 kbps", "96 kbps", "128 kbps"]);
        assert_eq!(list[idx as usize].id, "auto");
        assert_eq!(quality_choices("bogus").1, -1);
    }

    #[test]
    fn nice_ceiling_picks_readable_axis_maxima() {
        assert_eq!(nice_ceiling(0.0, 100.0), 100.0);
        assert_eq!(nice_ceiling(130.0, 1.0), 200.0);
        assert_eq!(nice_ceiling(201.0, 1.0), 250.0);
        assert_eq!(nice_ceiling(8400.0, 1.0), 10000.0);
        assert_eq!(nice_ceiling(4.2, 1.0), 5.0);
        assert_eq!(nice_ceiling(f32::NAN, 20.0), 20.0);
        assert_eq!(fmt_axis(10000.0, Unit::Kbps), "10 Mbps");
        assert_eq!(fmt_axis(2500.0, Unit::Kbps), "2.5 Mbps");
        assert_eq!(fmt_axis(250.0, Unit::Kbps), "250 kbps");
        assert_eq!(fmt_axis(2.5, Unit::Count), "2.5");
    }

    #[test]
    fn paths_break_at_gaps_and_never_draw_zeros_for_missing_data() {
        assert_eq!(path(&[None, None, None], 10.0), "");
        let p = path(&[Some(0.0), Some(10.0), None, Some(5.0), Some(5.0)], 10.0);
        assert_eq!(p.matches('M').count(), 2, "{p}");
        assert!(p.starts_with("M 0.00 100.00 L 30.00 0.00"), "{p}");
        let single = path(&[None, Some(5.0), None], 10.0);
        assert_eq!(single.matches('M').count(), 1);
        assert!(single.contains('L'), "isolated point stays visible: {single}");
        let clipped = path(&[Some(50.0), Some(-1.0), Some(f32::NAN)], 10.0);
        assert!(clipped.contains(" 0.00"), "values above the axis are clamped: {clipped}");
        assert_eq!(clipped.matches('M').count(), 1, "invalid values are gaps");
    }

    #[test]
    fn network_charts_have_units_legends_and_aligned_bins() {
        let mut m = NetMetricsSnapshot::default();
        m.hist_video = vec![Some(8000.0); HISTORY_LEN];
        m.hist_tx_audio = vec![None; HISTORY_LEN];
        *m.hist_tx_audio.last_mut().unwrap() = Some(66.0);
        m.hist_rtt = vec![Some(12.0)];
        let charts = network_charts(&m);
        assert_eq!(charts.len(), 4);
        let sent = &charts[0];
        assert_eq!(sent.y_max_label, "10 Mbps");
        assert_eq!(sent.y_mid_label, "5 Mbps");
        assert_eq!(sent.series[0].latest, "8.0 Mbps");
        assert_eq!(sent.series[2].latest, "66 kbps");
        assert_eq!(sent.series[1].commands, "", "no budget data = no line");
        assert!(!sent.empty);
        for c in &charts {
            for s in &c.series {
                assert_eq!(s.values.len(), HISTORY_LEN, "{} / {}", c.key, s.key);
            }
        }
        assert_eq!(charts[2].series[0].values[HISTORY_LEN - 1], "12 ms", "short histories are right-aligned");
        assert!(charts[3].empty);
        assert_eq!(charts[3].y_max_label, "5");
    }

    #[test]
    fn capture_line_describes_what_is_captured() {
        assert_eq!(capture_line(&CaptureStatus::default()), "");
        let c = CaptureStatus { endpoint_name: "Speakers".into(), bitrate_applied_bps: 64_000, backend: "wasapi-loopback", ..Default::default() };
        assert_eq!(capture_line(&c), "Speakers · 64 kbps Opus · WASAPI loopback");
        assert_eq!(fmt_rate(Some(1500.0)), "1.5 Mbps");
        assert_eq!(fmt_rate(None), "—");
        assert_eq!(fmt_pct(Some(2.0)), "2.0%");
    }
}
