//! Numeric records shared by the test socket and offline trace viewer.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const MAX_ROWS: usize = 240;
pub const MARKER: &str = "cheetah-timing ";

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    Client,
    Layout,
    Shell,
    Animation,
    Output,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Path {
    Headless,
    Nested,
    Composed,
    Direct,
    Protected,
    Rejected,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frame {
    pub id: u64,
    pub path: Path,
    pub reasons: Vec<Cause>,
    pub start_us: u64,
    pub prepare_us: u64,
    pub render_us: u64,
    pub submit_us: u64,
    pub refresh_millihz: i32,
    pub output_px: u64,
    pub repair_px: u64,
    pub gpu_ns: Option<u64>,
    pub completion: Option<Completion>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Completion {
    pub present_us: u64,
    pub ready_us: Option<u64>,
    pub touch_to_present_us: Option<u64>,
    pub sequence: u32,
    pub hw_clock: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Totals {
    pub submitted: u64,
    pub rejected: u64,
    pub callback_only: u64,
    pub metadata_only: u64,
    pub layout_waits: u64,
    pub missing_queries: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub frames: VecDeque<Frame>,
    pub totals: Totals,
    pub gpu_timer: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Frame { row: Frame },
    Gpu { id: u64, ns: u64 },
    Completion { id: u64, timing: Completion },
    Capabilities { timer: bool },
    QueryLoss { count: u64 },
    CallbackOnly,
    MetadataOnly,
    LayoutWait,
}

impl Report {
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Frame { row } => {
                if row.path == Path::Rejected {
                    self.totals.rejected += 1;
                } else {
                    self.totals.submitted += 1;
                }
                if self.frames.len() == MAX_ROWS {
                    self.frames.pop_front();
                }
                self.frames.push_back(row);
            }
            Event::Gpu { id, ns } => {
                if let Some(row) = self.get_mut(id) {
                    row.gpu_ns = Some(ns);
                }
            }
            Event::Completion { id, timing } => {
                if let Some(row) = self.get_mut(id) {
                    row.completion = Some(timing);
                }
            }
            Event::Capabilities { timer } => self.gpu_timer = Some(timer),
            Event::QueryLoss { count } => self.totals.missing_queries = count,
            Event::CallbackOnly => self.totals.callback_only += 1,
            Event::MetadataOnly => self.totals.metadata_only += 1,
            Event::LayoutWait => self.totals.layout_waits += 1,
        }
    }

    fn get_mut(&mut self, id: u64) -> Option<&mut Frame> {
        self.frames.iter_mut().rev().find(|row| row.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_results_only_patch_the_matching_retained_frame() {
        let mut report = Report::default();
        for id in 0..=MAX_ROWS as u64 {
            report.apply(Event::Frame {
                row: Frame {
                    id,
                    path: Path::Headless,
                    reasons: vec![Cause::Animation],
                    start_us: id * 10,
                    prepare_us: 1,
                    render_us: 2,
                    submit_us: 3,
                    refresh_millihz: 120000,
                    output_px: 100,
                    repair_px: 0,
                    gpu_ns: None,
                    completion: None,
                },
            });
        }
        report.apply(Event::Gpu { id: 0, ns: 42 });
        report.apply(Event::Gpu { id: 3, ns: 78 });
        report.apply(Event::Completion {
            id: 4,
            timing: Completion {
                present_us: 5,
                ready_us: None,
                touch_to_present_us: None,
                sequence: 1,
                hw_clock: true,
            },
        });
        assert_eq!(report.frames.len(), MAX_ROWS);
        assert_eq!(report.frames[0].id, 1);
        assert_eq!(
            report
                .frames
                .iter()
                .filter_map(|row| row.gpu_ns)
                .collect::<Vec<_>>(),
            [78]
        );
        assert_eq!(report.frames[2].id, 3);
        assert_eq!(report.frames[2].gpu_ns, Some(78));
        assert!(report.frames[2].completion.is_none());
        assert_eq!(report.frames[3].completion.as_ref().unwrap().present_us, 5);
        assert_eq!(report.totals.submitted, MAX_ROWS as u64 + 1);
    }
}
