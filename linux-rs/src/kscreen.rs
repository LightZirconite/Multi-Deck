//! Per-output scale application through kscreen-doctor, the Linux
//! counterpart of applying Engine.cs ratios.
//!
//! Reads the current topology from `kscreen-doctor -j` (JSON — the human
//! output is colourised and not meant for parsing) and applies changes as one
//! atomic invocation: `kscreen-doctor output.DP-2.scale.1.0 output.DP-3.scale.1.33`.
//! Only outputs whose |current - target| exceeds 1% are touched.
//!
//! Restorability rule (AGENTS.md §4, Linux edition): before the first real
//! apply, the scale every touched output had before Multi-Deck is recorded in
//! state.json under `originalScales`, so `restore` can put it back.

use std::collections::HashMap;

use serde_json::Value;

use crate::{config, log};

/// Same 1% significance threshold as Engine.NeedsCorrection on Windows.
const EPSILON: f64 = 0.01;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct KscreenOutput {
    pub name: String, // connector name, e.g. "DP-2"
    pub enabled: bool,
    pub connected: bool,
    pub scale: f64,    // default 1.0, see below
    pub priority: i64, // kscreen priority 1 is the primary output
    pub rotation: i64,
    pub mode_width: i32, // current mode, panel orientation
    pub mode_height: i32,
    pub pos_x: i64, // logical position in the virtual desktop
    pub pos_y: i64,
}

/// Current topology. Returns an empty list rather than erroring: display
/// enumeration races with hot-plug and must degrade gracefully.
pub fn query_outputs() -> Vec<KscreenOutput> {
    let (code, stdout, stderr) = crate::wizard::run_capture_streams(
        "kscreen-doctor",
        &["-j".into()],
        std::time::Duration::from_secs(10),
    );
    if code != 0 {
        log::error(&format!("kscreen-doctor -j exited {code}: {stderr}"));
        return Vec::new();
    }
    let data: Value = match serde_json::from_str(&stdout) {
        Ok(data) => data,
        Err(ex) => {
            log::error(&format!("kscreen-doctor returned invalid JSON: {ex}"));
            return Vec::new();
        }
    };
    parse_outputs(&data)
}

/// Split from query_outputs so tests can feed fixture JSON.
pub fn parse_outputs(data: &Value) -> Vec<KscreenOutput> {
    let mut outputs = Vec::new();
    let Some(raw_outputs) = data.get("outputs").and_then(Value::as_array) else {
        return outputs;
    };
    for raw in raw_outputs {
        let mut out = KscreenOutput {
            name: raw
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            enabled: raw.get("enabled").and_then(Value::as_bool).unwrap_or(false),
            connected: raw
                .get("connected")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            scale: raw.get("scale").and_then(Value::as_f64).unwrap_or(1.0),
            priority: raw.get("priority").and_then(Value::as_i64).unwrap_or(99),
            rotation: raw.get("rotation").and_then(Value::as_i64).unwrap_or(1),
            ..Default::default()
        };
        // The current mode carries the panel's own orientation; the output's
        // top-level "size" is already rotated, so it would defeat the
        // orientation matching done in the engine.
        let mode_id = raw.get("currentModeId").map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
        if let Some(modes) = raw.get("modes").and_then(Value::as_array) {
            for mode in modes {
                let id = mode.get("id").map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                });
                if id.is_some() && id == mode_id {
                    if let Some(size) = mode.get("size") {
                        out.mode_width =
                            size.get("width").and_then(Value::as_i64).unwrap_or(0) as i32;
                        out.mode_height =
                            size.get("height").and_then(Value::as_i64).unwrap_or(0) as i32;
                    }
                    break;
                }
            }
        }
        if let Some(pos) = raw.get("pos") {
            out.pos_x = pos.get("x").and_then(Value::as_i64).unwrap_or(0);
            out.pos_y = pos.get("y").and_then(Value::as_i64).unwrap_or(0);
        }
        outputs.push(out);
    }
    // Stable presentation order, same as kscreen.py: primary first, then
    // alphabetical — kscreen-doctor's JSON order is arbitrary.
    outputs.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.name.cmp(&b.name))
    });
    outputs
}

/// kscreen-doctor takes a plain decimal; KWin snaps to 1/24 internally.
fn fmt_scale(scale: f64) -> String {
    let s = format!("{scale:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// One atomic kscreen-doctor invocation covering scales and positions.
/// `targets` is an ordered list (insertion order matters: it mirrors the
/// Python dict, and makes the dry-run output deterministic).
pub fn build_command(targets: &[(String, f64)], positions: &[(String, i64, i64)]) -> Vec<String> {
    let mut args: Vec<String> = targets
        .iter()
        .map(|(name, scale)| format!("output.{name}.scale.{}", fmt_scale(*scale)))
        .collect();
    for (name, x, y) in positions {
        args.push(format!("output.{name}.position.{x},{y}"));
    }
    let mut command = vec!["kscreen-doctor".to_string()];
    command.extend(args);
    command
}

// KScreen Rotation enum: None=1, Left=2, Inverted=4, Right=8. Left/right
// swap the axes of the logical size.
fn is_rotated(rotation: i64) -> bool {
    rotation == 2 || rotation == 8
}

/// Logical (post-scale) size of an output. Python's round() is banker's
/// rounding; Rust's f64::round rounds half away from zero. The difference
/// only shows at an exact .5 logical pixel, which a 1/24-snapped scale
/// essentially never produces.
fn logical_size(out: &KscreenOutput, scale: f64) -> (i64, i64) {
    let (mut w, mut h) = (out.mode_width as f64, out.mode_height as f64);
    if is_rotated(out.rotation) {
        std::mem::swap(&mut w, &mut h);
    }
    let s = if scale == 0.0 { 1.0 } else { scale };
    ((w / s).round() as i64, (h / s).round() as i64)
}

/// Re-lay out the enabled outputs so the new logical sizes can neither
/// overlap nor leave dead gaps.
///
/// This is not cosmetic: changing a scale changes the output's logical
/// size (1920 px at 0.75 becomes 2560 logical px wide). Leaving the
/// neighbours at their old position makes the logical rectangles overlap,
/// and KWin then *duplicates* the shared region on both screens — measured
/// on the first real apply.
///
/// The layout is rebuilt along the dominant axis of the current
/// arrangement (side-by-side row or vertical stack), keeping the current
/// order and the overall origin. Exotic mixed layouts are flattened to
/// the dominant axis: a plain row beats duplicated pixels.
/// Only positions that actually change are returned.
pub fn layout_positions(
    outputs: &[KscreenOutput],
    new_scales: &HashMap<String, f64>,
) -> Vec<(String, i64, i64)> {
    let enabled: Vec<&KscreenOutput> = outputs
        .iter()
        .filter(|o| o.enabled && o.mode_width != 0 && o.mode_height != 0)
        .collect();
    if enabled.len() < 2 {
        return Vec::new();
    }
    let min_x = enabled.iter().map(|o| o.pos_x).min().unwrap_or(0);
    let max_x = enabled.iter().map(|o| o.pos_x).max().unwrap_or(0);
    let min_y = enabled.iter().map(|o| o.pos_y).min().unwrap_or(0);
    let max_y = enabled.iter().map(|o| o.pos_y).max().unwrap_or(0);
    let span_x = max_x - min_x;
    let span_y = max_y - min_y;
    let scale_of = |o: &KscreenOutput| new_scales.get(&o.name).copied().unwrap_or(o.scale);
    let mut positions: Vec<(String, i64, i64)> = Vec::new();
    if span_x >= span_y {
        let mut order = enabled.clone();
        order.sort_by_key(|o| (o.pos_x, o.pos_y));
        let (mut x, y) = (min_x, min_y);
        for o in order {
            if (x, y) != (o.pos_x, o.pos_y) {
                positions.push((o.name.clone(), x, y));
            }
            x += logical_size(o, scale_of(o)).0;
        }
    } else {
        let mut order = enabled;
        order.sort_by_key(|o| (o.pos_y, o.pos_x));
        let (x, mut y) = (min_x, min_y);
        for o in order {
            if (x, y) != (o.pos_x, o.pos_y) {
                positions.push((o.name.clone(), x, y));
            }
            y += logical_size(o, scale_of(o)).1;
        }
    }
    positions
}

/// Record the pre-Multi-Deck scale of every output we are about to touch.
/// Outputs already recorded keep their earliest value — the restore point
/// must be the state before we ever intervened, not before the latest run.
pub fn backup_original_scales(
    targets: &[(String, f64)],
    outputs: Option<&[KscreenOutput]>,
) -> std::io::Result<()> {
    let owned;
    let outputs = match outputs {
        Some(outputs) => outputs,
        None => {
            owned = query_outputs();
            &owned
        }
    };
    let mut state = config::load_state_checked()?;
    for (name, _) in targets {
        if let Some(out) = outputs.iter().find(|out| &out.name == name) {
            state["originalScales"]
                .as_object_mut()
                .unwrap()
                .entry(name.clone())
                .or_insert_with(|| serde_json::json!(out.scale));
        }
    }
    // Layout adjustment can move neighbours whose scale does not change.
    // Save their positions too, so restore returns the exact arrangement.
    for out in outputs.iter().filter(|out| out.enabled) {
        state["originalPositions"]
            .as_object_mut()
            .unwrap()
            .entry(out.name.clone())
            .or_insert_with(|| serde_json::json!([out.pos_x, out.pos_y]));
    }
    config::save_state(&state)
}

/// Outcome of an apply/restore. `changed` is (name, old, new); `command` is
/// the kscreen-doctor invocation (built even for a dry run, so the user can
/// inspect it); `saved` is set by restore_scales so the caller can tell
/// "nothing recorded" apart from "already at the recorded scales".
#[derive(Debug, Default)]
pub struct ApplyResult {
    pub changed: Vec<(String, f64, f64)>,
    pub command: Vec<String>,
    pub saved: Vec<(String, f64)>,
    pub error: Option<String>,
}

/// Apply (connector, scale) pairs atomically, skipping outputs already
/// within 1% of target and outputs that are not enabled (scaling a disabled
/// output would drag enablement questions into a pure scale change).
///
/// With dry_run nothing is executed and no state is written.
pub fn apply_scales(targets: &[(String, f64)], dry_run: bool) -> ApplyResult {
    with_state_lock(dry_run, || change_scales(targets, dry_run, None))
}

fn with_state_lock(dry_run: bool, operation: impl FnOnce() -> ApplyResult) -> ApplyResult {
    let _lock = if dry_run {
        None
    } else {
        match config::state_lock() {
            Ok(lock) => Some(lock),
            Err(error) => {
                return ApplyResult {
                    error: Some(error.to_string()),
                    ..Default::default()
                }
            }
        }
    };
    operation()
}

fn change_scales(targets: &[(String, f64)], dry_run: bool, restore: Option<&Value>) -> ApplyResult {
    if targets.iter().any(|(_, scale)| {
        !scale.is_finite() || *scale <= 0.0 || (restore.is_none() && *scale < 1.0)
    }) {
        return ApplyResult {
            error: Some("Invalid output scale; apply requires scales >= 1.0".into()),
            ..Default::default()
        };
    }
    let outputs: HashMap<String, KscreenOutput> = query_outputs()
        .into_iter()
        .map(|o| (o.name.clone(), o))
        .collect();
    if outputs.is_empty() {
        return ApplyResult {
            error: Some("No outputs available; cannot apply or verify restoration".into()),
            ..Default::default()
        };
    }
    if restore.is_some()
        && targets
            .iter()
            .any(|(name, _)| !outputs.get(name).is_some_and(|o| o.enabled))
    {
        return ApplyResult {
            error: Some(
                "Reconnect and enable every saved output before restoring; backup retained".into(),
            ),
            ..Default::default()
        };
    }
    if restore
        .and_then(|s| s.get("originalPositions"))
        .and_then(Value::as_object)
        .is_some_and(|positions| {
            positions
                .keys()
                .any(|name| !outputs.get(name).is_some_and(|o| o.enabled))
        })
    {
        return ApplyResult {
            error: Some(
                "Reconnect every saved output before restoring its layout; backup retained".into(),
            ),
            ..Default::default()
        };
    }
    let mut effective: Vec<(String, f64)> = Vec::new();
    let mut changed: Vec<(String, f64, f64)> = Vec::new();
    for (name, target) in targets {
        let Some(out) = outputs.get(name) else {
            log::warn(&format!(
                "Scale target for unknown output '{name}' ignored."
            ));
            continue;
        };
        if !out.enabled {
            log::debug(&format!("{name}: disabled output, scale left untouched."));
            continue;
        }
        if (out.scale - target).abs() <= EPSILON {
            continue;
        }
        effective.push((name.clone(), *target));
        changed.push((name.clone(), out.scale, *target));
    }

    // A scale change alters the output's logical size, so every neighbour
    // must be repositioned in the same atomic call — otherwise the logical
    // rectangles overlap and KWin duplicates the shared region.
    let all_outputs: Vec<KscreenOutput> = outputs.values().cloned().collect();
    let mut new_scales: HashMap<String, f64> = all_outputs
        .iter()
        .map(|o| (o.name.clone(), o.scale))
        .collect();
    for (name, scale) in &effective {
        new_scales.insert(name.clone(), *scale);
    }
    let positions = if let Some(saved) = restore
        .and_then(|s| s.get("originalPositions"))
        .and_then(Value::as_object)
        .filter(|p| !p.is_empty())
    {
        let mut positions = Vec::new();
        for (name, pos) in saved {
            let Some(out) = outputs.get(name).filter(|o| o.enabled) else {
                continue;
            };
            let (Some(x), Some(y)) = (
                pos.get(0).and_then(Value::as_i64),
                pos.get(1).and_then(Value::as_i64),
            ) else {
                return ApplyResult {
                    error: Some(format!("Invalid saved position for {name}")),
                    ..Default::default()
                };
            };
            if (x, y) != (out.pos_x, out.pos_y) {
                positions.push((name.clone(), x, y));
            }
        }
        positions
    } else if effective.is_empty() {
        Vec::new()
    } else {
        layout_positions(&all_outputs, &new_scales)
    };
    let command = if effective.is_empty() && positions.is_empty() {
        Vec::new()
    } else {
        build_command(&effective, &positions)
    };
    if dry_run || command.is_empty() {
        return ApplyResult {
            changed,
            command,
            ..Default::default()
        };
    }

    if restore.is_none() {
        if let Err(error) = backup_original_scales(&effective, Some(&all_outputs)) {
            return ApplyResult {
                command,
                error: Some(format!(
                    "Original display state could not be saved: {error}"
                )),
                ..Default::default()
            };
        }
    }
    log::info(&format!("Applying scales: {}", command.join(" ")));
    let (code, output) = crate::wizard::run_capture(
        &command[0],
        &command[1..],
        std::time::Duration::from_secs(30),
    );
    if code != 0 {
        let error = format!("kscreen-doctor exited {code}: {output}");
        log::error(&error);
        return ApplyResult {
            command,
            error: Some(error),
            ..Default::default()
        };
    }
    // A successful command is not proof that the compositor applied it.
    // Allow queued KScreen changes to settle, then verify both scales and
    // positions. Keep the recovery point even on a false-success response.
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        if outputs_match(&query_outputs(), &effective, &positions) {
            return ApplyResult {
                changed,
                command,
                ..Default::default()
            };
        }
    }
    ApplyResult {
        command,
        error: Some(
            "Compositor state does not match the requested scales/layout; restore point retained"
                .into(),
        ),
        ..Default::default()
    }
}

fn outputs_match(
    outputs: &[KscreenOutput],
    scales: &[(String, f64)],
    positions: &[(String, i64, i64)],
) -> bool {
    scales.iter().all(|(name, target)| {
        outputs.iter().any(|o| {
            o.name == *name && o.enabled && o.connected && (o.scale - target).abs() <= EPSILON
        })
    }) && positions.iter().all(|(name, x, y)| {
        outputs
            .iter()
            .any(|o| o.name == *name && o.enabled && o.connected && o.pos_x == *x && o.pos_y == *y)
    })
}

/// Read the restore point under the same lock as the mutation. A concurrent
/// apply must not add a new backup between reading state and restoring it.
pub fn restore_scales(dry_run: bool) -> ApplyResult {
    with_state_lock(dry_run, || restore_locked(dry_run))
}

fn restore_locked(dry_run: bool) -> ApplyResult {
    let state = match config::load_state_checked() {
        Ok(state) => state,
        Err(error) => {
            return ApplyResult {
                error: Some(format!("Cannot read restore point: {error}")),
                ..Default::default()
            }
        }
    };
    if state["originalScales"]
        .as_object()
        .unwrap()
        .values()
        .any(|v| !v.as_f64().is_some_and(|s| s.is_finite() && s > 0.0))
    {
        return ApplyResult {
            error: Some("Invalid saved scale in state.json".into()),
            ..Default::default()
        };
    }
    let saved: Vec<(String, f64)> = state
        .get("originalScales")
        .and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_f64().map(|s| (k.clone(), s)))
                .collect()
        })
        .unwrap_or_default();
    if saved.is_empty() && state["originalPositions"].as_object().unwrap().is_empty() {
        return ApplyResult::default();
    }
    let mut result = change_scales(&saved, dry_run, Some(&state));
    result.saved = saved;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_modes_and_positions() {
        let data = json!({
            "outputs": [{
                "name": "DP-2",
                "enabled": true,
                "connected": true,
                "scale": 1.25,
                "priority": 1,
                "rotation": 1,
                "currentModeId": "3",
                "modes": [
                    {"id": "1", "size": {"width": 640, "height": 480}},
                    {"id": "3", "size": {"width": 2560, "height": 1440}},
                ],
                "pos": {"x": 1920, "y": 0},
            }]
        });
        let outs = parse_outputs(&data);
        assert_eq!(outs.len(), 1);
        assert_eq!(outs[0].name, "DP-2");
        assert_eq!(outs[0].scale, 1.25);
        assert_eq!((outs[0].mode_width, outs[0].mode_height), (2560, 1440));
        assert_eq!(outs[0].pos_x, 1920);
    }

    #[test]
    fn missing_fields_get_defaults() {
        let data = json!({"outputs": [{"name": "HDMI-1"}]});
        let outs = parse_outputs(&data);
        assert_eq!(outs[0].scale, 1.0);
        assert_eq!(outs[0].priority, 99);
        assert!(!outs[0].enabled);
    }

    fn out(name: &str, scale: f64, w: i32, h: i32, x: i64, y: i64) -> KscreenOutput {
        KscreenOutput {
            name: name.to_string(),
            enabled: true,
            connected: true,
            scale,
            priority: 99,
            rotation: 1,
            mode_width: w,
            mode_height: h,
            pos_x: x,
            pos_y: y,
        }
    }

    /// Apply `positions` over the outputs, then assert the resulting logical
    /// rectangles are pairwise disjoint — the whole point of the relayout is
    /// that KWin duplicates any shared region on both screens.
    fn assert_no_overlap(
        outputs: &[KscreenOutput],
        new_scales: &HashMap<String, f64>,
        positions: &[(String, i64, i64)],
    ) {
        let rects: Vec<(i64, i64, i64, i64)> = outputs
            .iter()
            .filter(|o| o.enabled && o.mode_width != 0 && o.mode_height != 0)
            .map(|o| {
                let (x, y) = positions
                    .iter()
                    .find(|(n, _, _)| n == &o.name)
                    .map(|(_, px, py)| (*px, *py))
                    .unwrap_or((o.pos_x, o.pos_y));
                let (w, h) = logical_size(o, new_scales.get(&o.name).copied().unwrap_or(o.scale));
                (x, y, x + w, y + h)
            })
            .collect();
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let overlap = a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3;
                assert!(!overlap, "rectangles overlap: {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn fmt_scale_matches_python() {
        assert_eq!(fmt_scale(1.0), "1");
        assert_eq!(fmt_scale(0.75), "0.75");
        assert_eq!(fmt_scale(1.30), "1.3");
        assert_eq!(fmt_scale(1.33), "1.33");
    }

    #[test]
    fn build_command_orders_scales_then_positions() {
        let cmd = build_command(
            &[("DP-1".into(), 1.0), ("DP-2".into(), 1.25)],
            &[("DP-2".into(), 1536, 0)],
        );
        assert_eq!(
            cmd,
            vec![
                "kscreen-doctor",
                "output.DP-1.scale.1",
                "output.DP-2.scale.1.25",
                "output.DP-2.position.1536,0",
            ]
        );
    }

    /// The documented failure case: 1920 px at scale 0.75 becomes 2560
    /// logical px wide, so the neighbour at x=1920 must move to x=2560 in
    /// the same atomic call.
    #[test]
    fn row_rescales_first_output_and_neighbour_moves() {
        let outputs = vec![
            out("DP-1", 1.0, 1920, 1080, 0, 0),
            out("DP-2", 1.0, 1920, 1080, 1920, 0),
        ];
        let new_scales: HashMap<String, f64> = [("DP-1".to_string(), 0.75)].into_iter().collect();
        let positions = layout_positions(&outputs, &new_scales);
        assert_eq!(positions, vec![("DP-2".to_string(), 2560, 0)]);
        assert_no_overlap(&outputs, &new_scales, &positions);
    }

    #[test]
    fn row_rescales_second_output_keeps_first_put() {
        let outputs = vec![
            out("DP-1", 1.0, 1920, 1080, 0, 0),
            out("DP-2", 1.0, 2560, 1440, 1920, 0),
        ];
        let new_scales: HashMap<String, f64> = [("DP-2".to_string(), 1.25)].into_iter().collect();
        // DP-1's logical size is unchanged, so DP-2 stays at 1920: no work.
        let positions = layout_positions(&outputs, &new_scales);
        assert!(positions.is_empty());
        assert_no_overlap(&outputs, &new_scales, &positions);
    }

    #[test]
    fn row_of_three_with_middle_rescale() {
        let outputs = vec![
            out("A", 1.0, 1920, 1080, 0, 0),
            out("B", 1.0, 1920, 1080, 1920, 0),
            out("C", 1.0, 1920, 1080, 3840, 0),
        ];
        // B grows from 1920 to 2560 logical px: C must shift by 640.
        let new_scales: HashMap<String, f64> = [("B".to_string(), 0.75)].into_iter().collect();
        let positions = layout_positions(&outputs, &new_scales);
        assert_eq!(positions, vec![("C".to_string(), 4480, 0)]);
        assert_no_overlap(&outputs, &new_scales, &positions);
    }

    #[test]
    fn vertical_stack_relays_out_downward() {
        let outputs = vec![
            out("A", 1.0, 1920, 1080, 0, 0),
            out("B", 1.0, 1920, 1080, 0, 1080),
        ];
        // A shrinks from 1080 to 810 logical px tall: B must move up.
        let new_scales: HashMap<String, f64> = [("A".to_string(), 1.33)].into_iter().collect();
        let positions = layout_positions(&outputs, &new_scales);
        assert_eq!(positions, vec![("B".to_string(), 0, 812)]);
        assert_no_overlap(&outputs, &new_scales, &positions);
    }

    #[test]
    fn rotated_output_swaps_axes() {
        // Left rotation (2): the 1080x1920 panel is 1920 logical px wide.
        let mut rotated = out("A", 1.0, 1920, 1080, 0, 0);
        rotated.rotation = 2;
        let outputs = vec![rotated, out("B", 1.0, 1920, 1080, 1080, 0)];
        let new_scales: HashMap<String, f64> = HashMap::new();
        let positions = layout_positions(&outputs, &new_scales);
        // A occupies 1080 logical px wide; B is already exactly there.
        assert!(positions.is_empty());
        assert_no_overlap(&outputs, &new_scales, &positions);
    }

    #[test]
    fn mixed_row_and_column_flattens_to_dominant_axis() {
        // L-shaped layout, dominant axis horizontal (span_x 1920 > span_y 1080).
        let outputs = vec![
            out("A", 1.0, 1920, 1080, 0, 0),
            out("B", 1.0, 1920, 1080, 1920, 0),
            out("C", 1.0, 1920, 1080, 1920, 1080),
        ];
        let new_scales: HashMap<String, f64> = HashMap::new();
        let positions = layout_positions(&outputs, &new_scales);
        // Flattened to a plain row: C goes to (3840, 0).
        assert_eq!(positions, vec![("C".to_string(), 3840, 0)]);
        assert_no_overlap(&outputs, &new_scales, &positions);
    }

    #[test]
    fn single_or_no_enabled_output_is_untouched() {
        let outputs = vec![out("A", 1.0, 1920, 1080, 0, 0)];
        let new_scales: HashMap<String, f64> = [("A".to_string(), 2.0)].into_iter().collect();
        assert!(layout_positions(&outputs, &new_scales).is_empty());

        let mut disabled = out("B", 1.0, 1920, 1080, 1920, 0);
        disabled.enabled = false;
        let outputs = vec![out("A", 1.0, 1920, 1080, 0, 0), disabled];
        assert!(layout_positions(&outputs, &new_scales).is_empty());
    }

    #[test]
    fn backup_records_earliest_value_only() {
        // Redirect config/state into a temp dir before the first access;
        // config paths are memoized in a OnceLock, so this must run before
        // any other test resolves them (none do today).
        let dir =
            std::env::temp_dir().join(format!("multideck-kscreen-test-{}", std::process::id()));
        std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
        std::env::set_var("XDG_DATA_HOME", dir.join("data"));

        // restore with nothing recorded is a no-op (no kscreen-doctor run).
        let result = restore_scales(true);
        assert!(result.command.is_empty());
        assert!(result.saved.is_empty());
        assert!(result.error.is_none());

        let outputs = vec![out("DP-1", 1.0, 1920, 1080, 0, 0)];
        let targets = vec![("DP-1".to_string(), 1.5)];
        backup_original_scales(&targets, Some(&outputs)).unwrap();
        let state = config::load_state();
        assert_eq!(state["originalScales"]["DP-1"], json!(1.0));

        // A second apply must not overwrite the restore point with the
        // post-first-apply scale.
        let outputs = vec![out("DP-1", 1.5, 1920, 1080, 0, 0)];
        backup_original_scales(&targets, Some(&outputs)).unwrap();
        let state = config::load_state();
        assert_eq!(state["originalScales"]["DP-1"], json!(1.0));

        // Targets for outputs absent from the current topology are skipped.
        let targets = vec![("GONE-1".to_string(), 1.5)];
        backup_original_scales(&targets, Some(&outputs)).unwrap();
        let state = config::load_state();
        assert!(state["originalScales"].get("GONE-1").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
