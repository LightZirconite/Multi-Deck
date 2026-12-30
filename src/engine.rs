//! Correlate KScreen outputs with EDID and compute relative pixel density.
//! The lowest-density enabled panel is the fallback reference so automatic
//! compositor targets stay at or above 100%.

use std::collections::HashMap;

use serde_json::Value;

use crate::{edid, kscreen, log};

/// One physical display: the kscreen output plus its EDID identity.
#[derive(Debug, Clone, Default)]
pub struct Monitor {
    pub connector: String,
    pub output: Option<kscreen::KscreenOutput>,
    pub identity: Option<edid::EdidInfo>,
    pub width_mm: f64, // already matched to the desktop orientation
    pub height_mm: f64,
}

impl Monitor {
    pub fn stable_key(&self) -> String {
        if let Some(id) = &self.identity {
            return id.stable_key();
        }
        // No EDID at all: the connector name is all we have, and it follows
        // the port rather than the panel. Better than nothing, never trusted
        // with a config rule the user did not write.
        format!("UNKNOWN#{}", self.connector)
    }

    pub fn model(&self) -> String {
        if let Some(id) = &self.identity {
            if !id.model.is_empty() {
                return id.model.clone();
            }
            if !id.hardware_id().is_empty() {
                return id.hardware_id();
            }
        }
        self.connector.clone()
    }

    pub fn enabled(&self) -> bool {
        self.output.as_ref().map(|o| o.enabled).unwrap_or(false)
    }

    pub fn current_scale(&self) -> f64 {
        self.output.as_ref().map(|o| o.scale).unwrap_or(1.0)
    }

    pub fn pixel_width(&self) -> i32 {
        self.output.as_ref().map(|o| o.mode_width).unwrap_or(0)
    }

    pub fn pixel_height(&self) -> i32 {
        self.output.as_ref().map(|o| o.mode_height).unwrap_or(0)
    }

    /// True physical pixel density, from EDID physical dimensions.
    pub fn ppi(&self) -> f64 {
        if self.width_mm > 1.0 && self.pixel_width() > 0 {
            return self.pixel_width() as f64 / (self.width_mm / 25.4);
        }
        0.0
    }

    pub fn describe(&self) -> String {
        let size = match &self.identity {
            Some(id) if id.diagonal_inches() > 1.0 => format!("{:.1}\"", id.diagonal_inches()),
            _ => "?".to_string(),
        };
        let ppi = if self.ppi() > 1.0 {
            format!("{:.1} PPI", self.ppi())
        } else {
            "PPI unknown".to_string()
        };
        format!(
            "{} — {}x{}, {}, {}, {:.0}%",
            self.model(),
            self.pixel_width(),
            self.pixel_height(),
            size,
            ppi,
            self.current_scale() * 100.0
        )
    }
}

/// Owns the display model. Everything else asks this.
pub struct Engine {
    pub config: Value,
    pub monitors: Vec<Monitor>,
    /// Index of the reference panel in `monitors`.
    pub reference: Option<usize>,
}

impl Engine {
    /// Live engine: queries kscreen and sysfs. Use `build` in tests.
    pub fn new(config: Value) -> Self {
        let outputs: HashMap<String, kscreen::KscreenOutput> = kscreen::query_outputs()
            .into_iter()
            .map(|o| (o.name.clone(), o))
            .collect();
        let identities: HashMap<String, edid::EdidInfo> =
            edid::enumerate_edids().into_iter().collect();
        Self::build(config, outputs, identities)
    }

    /// Pure construction path: the topology is supplied, nothing is probed.
    pub fn build(
        config: Value,
        outputs: HashMap<String, kscreen::KscreenOutput>,
        identities: HashMap<String, edid::EdidInfo>,
    ) -> Self {
        let mut eng = Engine {
            config,
            monitors: Vec::new(),
            reference: None,
        };
        eng.refresh_from(outputs, identities);
        eng
    }

    /// Re-reads the physical display topology from the supplied snapshots.
    /// This is the single recovery path after hot-plug, dock, resume and
    /// unlock (the live path re-snapshots and calls this).
    pub fn refresh_from(
        &mut self,
        outputs: HashMap<String, kscreen::KscreenOutput>,
        identities: HashMap<String, edid::EdidInfo>,
    ) {
        let mut monitors: Vec<Monitor> = Vec::new();
        let mut names: Vec<&String> = outputs.keys().collect();
        // Restore stable presentation order after the HashMap lookup.
        names.sort_by(|a, b| {
            outputs[*a]
                .priority
                .cmp(&outputs[*b].priority)
                .then_with(|| a.cmp(b))
        });
        for connector in names {
            let output = &outputs[connector];
            if !output.connected {
                continue;
            }
            match identities.get(connector) {
                None => {
                    log::warn(&format!(
                        "{connector}: no readable EDID; density will be treated as unknown."
                    ));
                    monitors.push(Monitor {
                        connector: connector.clone(),
                        output: Some(output.clone()),
                        ..Default::default()
                    });
                }
                Some(identity) => {
                    let (width_mm, height_mm) = edid::match_orientation(
                        identity.width_mm,
                        identity.height_mm,
                        output.mode_width,
                        output.mode_height,
                    );
                    monitors.push(Monitor {
                        connector: connector.clone(),
                        output: Some(output.clone()),
                        identity: Some(identity.clone()),
                        width_mm,
                        height_mm,
                    });
                }
            }
        }

        let reference = self.pick_reference(&monitors);
        self.monitors = monitors;
        self.reference = reference;

        let ref_desc = self
            .reference_monitor()
            .map(|m| m.describe())
            .unwrap_or_else(|| "none".to_string());
        log::info(&format!(
            "Displays: {} connected, reference = {ref_desc}",
            self.monitors.len()
        ));
        for i in 0..self.monitors.len() {
            let m = &self.monitors[i];
            log::debug(&format!(
                "  {:<32} {}  ratio={:.4}  managed={}",
                m.stable_key(),
                m.describe(),
                self.relative_scale(m),
                self.is_managed(m)
            ));
        }
    }

    pub fn reference_monitor(&self) -> Option<&Monitor> {
        self.reference.map(|i| &self.monitors[i])
    }

    fn pick_reference(&self, monitors: &[Monitor]) -> Option<usize> {
        if let Some(configured) = self.config.get("referenceMonitor").and_then(Value::as_str) {
            if !configured.is_empty() {
                if let Some(i) = monitors
                    .iter()
                    .position(|m| m.enabled() && m.stable_key() == configured)
                {
                    return Some(i);
                }
                log::warn(&format!(
                    "Configured referenceMonitor '{configured}' is not connected; falling back."
                ));
            }
        }

        // Lowest-density enabled display: every other target scale then
        // lands at >= 1.0, and a disconnected primary cannot stall the tool.
        let mut enabled_known = monitors
            .iter()
            .enumerate()
            .filter(|(_, m)| m.enabled() && m.ppi() > 1.0);
        if let Some((i, _)) = enabled_known.next() {
            let mut best = i;
            let mut best_ppi = monitors[i].ppi();
            for (j, m) in enabled_known {
                if m.ppi() < best_ppi {
                    best = j;
                    best_ppi = m.ppi();
                }
            }
            return Some(best);
        }
        if let Some(i) = monitors.iter().position(|m| m.enabled()) {
            return Some(i);
        }
        if monitors.is_empty() {
            None
        } else {
            Some(0)
        }
    }

    /// Correction factor for this display so apparent physical size matches
    /// the reference display.
    pub fn relative_scale(&self, monitor: &Monitor) -> f64 {
        self.known_scale(monitor).unwrap_or(1.0)
    }

    // The neutral display value is not a measurement. Dividing a known
    // ratio by that fallback would invent a factor on three-screen setups.
    fn known_scale(&self, monitor: &Monitor) -> Option<f64> {
        let reference = self.reference_monitor()?;
        if monitor.stable_key() == reference.stable_key() {
            return Some(1.0);
        }

        if let Some(rule) = self
            .config
            .get("monitors")
            .and_then(Value::as_object)
            .and_then(|m| m.get(&monitor.stable_key()))
        {
            if let Some(ov) = rule.get("scaleOverride").and_then(Value::as_f64) {
                return Some(clamp(ov));
            }
        }

        if monitor.ppi() <= 1.0 || reference.ppi() <= 1.0 {
            // Without EDID dimensions there is no honest ratio to compute.
            // Doing nothing beats guessing.
            return None;
        }

        Some(clamp(monitor.ppi() / reference.ppi()))
    }

    pub fn is_managed(&self, monitor: &Monitor) -> bool {
        if let Some(rule) = self
            .config
            .get("monitors")
            .and_then(Value::as_object)
            .and_then(|m| m.get(&monitor.stable_key()))
        {
            if let Some(manage) = rule.get("manage").and_then(Value::as_bool) {
                return manage;
            }
        }
        true
    }

    /// Hot-reload path: swap the config. The caller re-snapshots the
    /// topology and calls refresh_from.
    pub fn replace_config(&mut self, cfg: Value) {
        self.config = cfg;
    }

    pub fn find(&self, connector: &str) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.connector == connector)
    }

    /// Viewing preference for window frames only. Keep the underlying
    /// density available unchanged for KScreen and optional application zoom.
    pub fn window_size_percent(&self, monitor: &Monitor) -> f64 {
        self.config["monitors"][monitor.stable_key()]["windowSizePercent"]
            .as_f64()
            .unwrap_or(100.0)
    }

    /// Desired size multiplier when moving from a to b.
    pub fn transition_factor(&self, a: &Monitor, b: &Monitor) -> f64 {
        let (Some(from), Some(to)) = (self.known_scale(a), self.known_scale(b)) else {
            return 1.0;
        };
        // Applying the preference to both endpoints also works when the
        // reference changes, and guarantees reciprocal return factors.
        let f = (to * self.window_size_percent(b)) / (from * self.window_size_percent(a));
        if f.is_finite() && f > 0.0 {
            f
        } else {
            1.0
        }
    }

    /// True when the pair differs enough to be worth acting on. One percent
    /// is well below what the eye resolves and well above float noise.
    pub fn needs_correction(&self, a: &Monitor, b: &Monitor) -> bool {
        if a.connector == b.connector || !a.enabled() || !b.enabled() {
            return false;
        }
        if !self.is_managed(a) || !self.is_managed(b) {
            return false;
        }
        let factor = self.transition_factor(a, b);
        // Treat near-equal sizes symmetrically. A one-way correction would
        // accumulate on repeated crossings near the threshold.
        factor.min(factor.recip()) < 0.99
    }

    /// {connector: compositor scale} for every managed, enabled output whose
    /// current scale differs from the target by more than 1%.
    ///
    /// Targets are clamped to >= 1.0: sub-100% output scales break XWayland
    /// clients (observed live on this machine: Electron/X11 apps maximize
    /// onto only part of the output, overlay windows anchor to stale
    /// absolute coordinates). Equalization must go *upward* — the
    /// lowest-density display stays at 1.0 and the denser ones scale up.
    /// A requested sub-1.0 target is refused and logged, not applied.
    pub fn target_scales(&self) -> Vec<(String, f64)> {
        let mut targets = Vec::new();
        for m in &self.monitors {
            if !m.enabled() || !self.is_managed(m) {
                continue;
            }
            let overridden = self
                .config
                .get("monitors")
                .and_then(|rules| rules.get(m.stable_key()))
                .and_then(|rule| rule.get("scaleOverride"))
                .and_then(Value::as_f64)
                .is_some();
            if m.ppi() <= 1.0 && !overridden {
                continue; // Unknown density is not permission to reset an existing scale to 1.
            }
            let target = (self.relative_scale(m) * 100.0).round() / 100.0;
            if target < 1.0 {
                log::warn(&format!(
                    "{}: computed scale {target:.2} is below 1.0; refusing (breaks XWayland \
                     apps). Pick the lowest-density display as referenceMonitor instead.",
                    m.connector
                ));
                continue;
            }
            if (m.current_scale() - target).abs() > 0.01 {
                targets.push((m.connector.clone(), target));
            }
        }
        targets
    }

    /// True when at least two managed displays differ in density: the tool's
    /// reason to exist on this machine right now.
    #[cfg(test)]
    pub fn has_work_to_do(&self) -> bool {
        let managed: Vec<&Monitor> = self
            .monitors
            .iter()
            .filter(|m| self.is_managed(m))
            .collect();
        for i in 0..managed.len() {
            for j in (i + 1)..managed.len() {
                if self.needs_correction(managed[i], managed[j]) {
                    return true;
                }
            }
        }
        false
    }
}

/// Guards against absurd values from a malformed EDID or a typo in the
/// config.
fn clamp(value: f64) -> f64 {
    if !value.is_finite() {
        return 1.0;
    }
    value.clamp(0.25, 4.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn output(name: &str, enabled: bool, scale: f64, w: i32, h: i32) -> kscreen::KscreenOutput {
        kscreen::KscreenOutput {
            name: name.to_string(),
            enabled,
            connected: true,
            scale,
            mode_width: w,
            mode_height: h,
            ..Default::default()
        }
    }

    fn identity(connector: &str, hw: &str, serial: &str, w_mm: f64, h_mm: f64) -> edid::EdidInfo {
        edid::EdidInfo {
            connector: connector.to_string(),
            manufacturer: hw[..3].to_string(),
            product_code: hw[3..].to_string(),
            serial: serial.to_string(),
            width_mm: w_mm,
            height_mm: h_mm,
            ..Default::default()
        }
    }

    /// Two 27"-class displays: DP-1 at 1080p (coarse), DP-2 at 1440p (dense).
    fn two_displays() -> (
        HashMap<String, kscreen::KscreenOutput>,
        HashMap<String, edid::EdidInfo>,
    ) {
        let outputs = HashMap::from([
            ("DP-1".to_string(), output("DP-1", true, 1.0, 1920, 1080)),
            ("DP-2".to_string(), output("DP-2", true, 1.0, 2560, 1440)),
        ]);
        let ids = HashMap::from([
            (
                "DP-1".to_string(),
                identity("DP-1", "ACR0001", "S1", 597.0, 336.0),
            ),
            (
                "DP-2".to_string(),
                identity("DP-2", "ACR0002", "S2", 597.0, 336.0),
            ),
        ]);
        (outputs, ids)
    }

    #[test]
    fn reference_falls_back_to_lowest_density_enabled() {
        let (outputs, ids) = two_displays();
        let eng = Engine::build(json!({}), outputs, ids);
        let reference = eng.reference_monitor().unwrap();
        // 1080p on the same panel size is the coarser display.
        assert_eq!(reference.connector, "DP-1");
        let dp2 = eng.find("DP-2").unwrap();
        assert!((eng.relative_scale(dp2) - 4.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn configured_reference_wins() {
        let (outputs, ids) = two_displays();
        let cfg = json!({"referenceMonitor": "ACR0002#S2"});
        let eng = Engine::build(cfg, outputs, ids);
        assert_eq!(eng.reference_monitor().unwrap().connector, "DP-2");
        // DP-1 is coarser than the reference: ratio 0.75.
        let dp1 = eng.find("DP-1").unwrap();
        assert!((eng.relative_scale(dp1) - 0.75).abs() < 1e-9);
    }

    #[test]
    fn unknown_density_preserves_an_existing_compositor_scale() {
        let (mut outputs, mut ids) = two_displays();
        ids.remove("DP-2");
        outputs.get_mut("DP-2").unwrap().scale = 1.5;
        let eng = Engine::build(json!({}), outputs, ids);
        assert!(eng.target_scales().is_empty());
    }

    #[test]
    fn unreadable_edid_gets_ratio_1() {
        let (mut outputs, mut ids) = two_displays();
        // Zero the dimensions of DP-2: density unknown.
        ids.get_mut("DP-2").unwrap().width_mm = 0.0;
        ids.get_mut("DP-2").unwrap().height_mm = 0.0;
        outputs.get_mut("DP-2").unwrap().enabled = false; // keep DP-1 the reference
        let eng = Engine::build(json!({}), outputs, ids);
        let dp2 = eng.find("DP-2").unwrap();
        assert_eq!(eng.relative_scale(dp2), 1.0);
    }

    #[test]
    fn ratio_clamped_to_quarter_to_four() {
        let (outputs, ids) = two_displays();
        let cfg = json!({"monitors": {"ACR0002#S2": {"scaleOverride": 42.0}}});
        let eng = Engine::build(cfg, outputs.clone(), ids.clone());
        assert_eq!(eng.relative_scale(eng.find("DP-2").unwrap()), 4.0);
        let cfg = json!({"monitors": {"ACR0002#S2": {"scaleOverride": 0.01}}});
        let eng = Engine::build(cfg, outputs, ids);
        assert_eq!(eng.relative_scale(eng.find("DP-2").unwrap()), 0.25);
        assert_eq!(clamp(f64::NAN), 1.0);
        assert_eq!(clamp(f64::INFINITY), 1.0);
    }

    #[test]
    fn sub_1_targets_are_refused() {
        let (outputs, ids) = two_displays();
        // Pin the dense display as reference: DP-1 would need 0.75.
        let cfg = json!({"referenceMonitor": "ACR0002#S2"});
        let eng = Engine::build(cfg, outputs, ids);
        let targets = eng.target_scales();
        assert!(targets.iter().all(|(_, t)| *t >= 1.0));
        assert!(!targets.iter().any(|(n, _)| n == "DP-1"));
        // Reference itself is at target 1.00 already: nothing pending.
        assert!(targets.is_empty());
    }

    #[test]
    fn target_scales_equalize_upward() {
        let (outputs, ids) = two_displays();
        let eng = Engine::build(json!({}), outputs, ids);
        let targets = eng.target_scales();
        assert_eq!(targets, vec![("DP-2".to_string(), 1.33)]);
    }

    #[test]
    fn window_percent_is_reciprocal_and_independent_of_zoom_and_output_scales() {
        let (outputs, ids) = two_displays();
        for reference in ["ACR0001#S1", "ACR0002#S2"] {
            let config = json!({"referenceMonitor": reference});
            let unadjusted = Engine::build(config.clone(), outputs.clone(), ids.clone());
            let mut cfg = config;
            cfg["monitors"] = json!({"ACR0001#S1": {"windowSizePercent": 110}});
            let eng = Engine::build(cfg, outputs.clone(), ids.clone());
            let coarse = eng.find("DP-1").unwrap();
            let dense = eng.find("DP-2").unwrap();
            let outgoing = eng.transition_factor(dense, coarse);
            let back = eng.transition_factor(coarse, dense);
            assert!((outgoing * 1600.0 - 1320.0).abs() < 1e-9);
            assert!((outgoing * 1000.0 - 825.0).abs() < 1e-9);
            assert!((back * outgoing - 1.0).abs() < 1e-12);
            assert_eq!(eng.target_scales(), unadjusted.target_scales());
            for monitor in [coarse, dense] {
                assert_eq!(
                    eng.relative_scale(monitor),
                    unadjusted.relative_scale(unadjusted.find(&monitor.connector).unwrap())
                );
            }
        }
    }

    #[test]
    fn window_percent_follows_the_panel_and_uses_both_ends() {
        let (mut outputs, mut ids) = two_displays();
        let mut coarse = outputs.remove("DP-1").unwrap();
        coarse.name = "DP-4".to_owned();
        outputs.insert(coarse.name.clone(), coarse);
        let moved = ids.remove("DP-1").unwrap();
        ids.insert("DP-4".into(), moved);
        let cfg = json!({"monitors": {
            "ACR0001#S1": {"windowSizePercent":110},
            "ACR0002#S2": {"windowSizePercent":105}
        }});
        let eng = Engine::build(cfg, outputs, ids);
        let factor = eng.transition_factor(eng.find("DP-2").unwrap(), eng.find("DP-4").unwrap());
        assert!((factor - 0.75 * 110.0 / 105.0).abs() < 1e-12);
    }

    #[test]
    fn transition_factor_and_needs_correction() {
        let (outputs, ids) = two_displays();
        let eng = Engine::build(json!({}), outputs, ids);
        let dp1 = eng.find("DP-1").unwrap().clone();
        let dp2 = eng.find("DP-2").unwrap().clone();
        assert!((eng.transition_factor(&dp1, &dp2) - 4.0 / 3.0).abs() < 1e-9);
        assert!(eng.needs_correction(&dp1, &dp2));
        assert!(!eng.needs_correction(&dp1, &dp1));
        // Unmanaged monitors never need correction.
        let cfg = json!({"monitors": {"ACR0002#S2": {"manage": false}}});
        let (outputs, ids) = two_displays();
        let eng = Engine::build(cfg, outputs, ids);
        let dp1 = eng.find("DP-1").unwrap().clone();
        let dp2 = eng.find("DP-2").unwrap().clone();
        assert!(!eng.needs_correction(&dp1, &dp2));
        assert!(!eng.has_work_to_do());
    }

    #[test]
    fn disabled_or_unmeasured_third_output_does_not_scale_a_window() {
        let (mut outputs, ids) = two_displays();
        outputs.insert("DP-3".into(), output("DP-3", true, 1.0, 1920, 1080));
        let eng = Engine::build(json!({}), outputs, ids);
        let dense = eng.find("DP-2").unwrap();
        let unknown = eng.find("DP-3").unwrap();
        assert!(!eng.needs_correction(unknown, dense));
        assert!(!eng.needs_correction(dense, unknown));
        let mut disabled = eng.find("DP-1").unwrap().clone();
        disabled.output.as_mut().unwrap().enabled = false;
        assert!(!eng.needs_correction(dense, &disabled));
        assert!(!eng.needs_correction(&disabled, dense));
    }

    #[test]
    fn unknown_edid_monitor_uses_connector_key() {
        let outputs = HashMap::from([(
            "HDMI-1".to_string(),
            output("HDMI-1", true, 1.0, 1920, 1080),
        )]);
        let eng = Engine::build(json!({}), outputs, HashMap::new());
        let m = eng.find("HDMI-1").unwrap();
        assert_eq!(m.stable_key(), "UNKNOWN#HDMI-1");
        assert_eq!(eng.relative_scale(m), 1.0);
    }
}
