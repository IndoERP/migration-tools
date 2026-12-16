//! A highlight follows new counts only. An idle connector, a blocked output or
//! a receipt check must not keep sending animated rows through the graph.
use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Activity(BTreeMap<u32, Duration>);

impl Activity {
    pub(super) fn observe(&mut self, before: &Stats, after: &Stats, elapsed: Duration) {
        for (&id, &count) in &after.per_node {
            if count > before.per_node.get(&id).copied().unwrap_or_default() {
                self.0.insert(id, elapsed);
            }
        }
    }

    pub(super) fn phase(&self, id: u32, elapsed: Duration) -> Option<f32> {
        let last = self.0.get(&id)?;
        (elapsed.saturating_sub(*last) < Duration::from_millis(220))
            .then(|| (elapsed.as_secs_f32() * 1.25 + (id % 7) as f32 * 0.11).fract())
    }
}

/// Shapes have constant cost and no dependency on the number of rows read.
pub(super) fn shine(p: &Painter, from: Pos2, to: Pos2, tint: Color32, phase: f32) {
    let tip = from.lerp(to, phase);
    let tail = from.lerp(to, (phase - 0.21).max(0.));
    p.line_segment([tail, tip], Stroke::new(2., tint));
    p.circle_filled(tip, 4., tint.gamma_multiply(0.22));
    p.circle_filled(tip, 2., TEXT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_or_stalled_steps_stop_animating() {
        let mut pulses = Activity::default();
        let rows = Stats {
            read: 10,
            filtered: 10,
            per_node: [(1, 10), (2, 0), (3, 0)].into(),
            ..Default::default()
        };
        pulses.observe(&Stats::default(), &rows, Duration::ZERO);
        assert!(pulses.phase(1, Duration::ZERO).is_some());
        assert!(pulses.phase(2, Duration::ZERO).is_none());
        let later = Duration::from_millis(250);
        pulses.observe(&rows, &rows, later);
        assert!(pulses.phase(1, later).is_none());
    }
}
