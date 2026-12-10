use crate::model::Rig;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

const MAX_HISTORY: usize = 50;
const COALESCE_WINDOW: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub index: usize,
    pub label: String,
    pub timestamp: DateTime<Utc>,
    pub is_current: bool,
}

#[derive(Debug, Clone)]
struct Snapshot {
    label: String,
    coalesce_key: Option<String>,
    timestamp: DateTime<Utc>,
    instant: Instant,
    rig: Rig,
}

/// 50-step coalescing Undo/Redo + A/B Compare engine (inspired by HeadRush Control).
#[derive(Debug, Clone)]
pub struct RigHistory {
    original: Rig,
    snapshots: Vec<Snapshot>,
    cursor: usize,
    saved_cursor: Option<usize>,
    comparing_original: bool,
    dirty: bool,
}

impl RigHistory {
    pub fn new(initial: Rig) -> Self {
        let snap = Snapshot {
            label: "Loaded rig".into(),
            coalesce_key: None,
            timestamp: Utc::now(),
            instant: Instant::now(),
            rig: initial.clone(),
        };
        Self {
            original: initial,
            snapshots: vec![snap],
            cursor: 0,
            saved_cursor: Some(0),
            comparing_original: false,
            dirty: false,
        }
    }

    /// Initialize history when restoring an autosaved draft over a committed saved rig.
    /// Keeps the committed rig at index 0 so Undo and A/B Compare work seamlessly.
    pub fn from_draft(saved_original: Rig, draft: Rig) -> Self {
        let now = Instant::now();
        let orig_snap = Snapshot {
            label: "Saved rig".into(),
            coalesce_key: None,
            timestamp: saved_original.updated_at,
            instant: now,
            rig: saved_original.clone(),
        };
        let draft_snap = Snapshot {
            label: "Restored autosaved draft".into(),
            coalesce_key: None,
            timestamp: draft.updated_at,
            instant: now,
            rig: draft,
        };
        Self {
            original: saved_original,
            snapshots: vec![orig_snap, draft_snap],
            cursor: 1,
            saved_cursor: Some(0),
            comparing_original: false,
            dirty: true,
        }
    }

    pub fn push(&mut self, label: impl Into<String>, coalesce_key: Option<String>, rig: Rig) {
        self.comparing_original = false;
        let now = Instant::now();
        let label_str = label.into();

        // Truncate redo tail if we branched from an earlier point.
        if self.cursor + 1 < self.snapshots.len() {
            self.snapshots.truncate(self.cursor + 1);
            if self.saved_cursor.is_some_and(|sc| sc > self.cursor) {
                self.saved_cursor = None;
            }
        }

        // Coalesce continuous knob/slider drags into one undo step.
        if let Some(ref key) = coalesce_key {
            if let Some(last) = self.snapshots.last_mut() {
                if self.cursor > 0
                    && self.saved_cursor != Some(self.cursor)
                    && last.coalesce_key.as_deref() == Some(key.as_str())
                    && now.duration_since(last.instant) <= COALESCE_WINDOW
                {
                    last.rig = rig;
                    last.instant = now;
                    last.timestamp = Utc::now();
                    last.label = label_str;
                    self.dirty = self.saved_cursor != Some(self.cursor);
                    return;
                }
            }
        }

        self.snapshots.push(Snapshot {
            label: label_str,
            coalesce_key,
            timestamp: Utc::now(),
            instant: now,
            rig,
        });

        if self.snapshots.len() > MAX_HISTORY {
            let overflow = self.snapshots.len() - MAX_HISTORY;
            self.snapshots.drain(0..overflow);
            self.saved_cursor = self.saved_cursor.and_then(|sc| sc.checked_sub(overflow));
        }
        self.cursor = self.snapshots.len() - 1;
        self.dirty = self.saved_cursor != Some(self.cursor);
    }

    pub fn undo(&mut self) -> Option<Rig> {
        self.comparing_original = false;
        if self.cursor > 0 {
            self.cursor -= 1;
            self.dirty = self.saved_cursor != Some(self.cursor);
            Some(self.snapshots[self.cursor].rig.clone())
        } else {
            None
        }
    }

    pub fn redo(&mut self) -> Option<Rig> {
        self.comparing_original = false;
        if self.cursor + 1 < self.snapshots.len() {
            self.cursor += 1;
            self.dirty = self.saved_cursor != Some(self.cursor);
            Some(self.snapshots[self.cursor].rig.clone())
        } else {
            None
        }
    }

    pub fn jump(&mut self, index: usize) -> Option<Rig> {
        self.comparing_original = false;
        if index < self.snapshots.len() {
            self.cursor = index;
            self.dirty = self.saved_cursor != Some(self.cursor);
            Some(self.snapshots[self.cursor].rig.clone())
        } else {
            None
        }
    }

    pub fn toggle_compare(&mut self) -> Rig {
        self.comparing_original = !self.comparing_original;
        if self.comparing_original {
            self.original.clone()
        } else {
            self.snapshots[self.cursor].rig.clone()
        }
    }

    /// Return the current edited rig snapshot even while A/B comparing the original.
    pub fn current_edited_rig(&self) -> Rig {
        self.snapshots[self.cursor].rig.clone()
    }

    pub fn original_rig(&self) -> Rig {
        self.original.clone()
    }

    pub fn update_metadata(&mut self, name: &str, color: Option<&str>, clear_spillover: Option<bool>) {
        self.original.name = name.to_string();
        if let Some(c) = color {
            self.original.color = c.to_string();
        }
        if let Some(cs) = clear_spillover {
            self.original.clear_spillover = cs;
        }
        for s in &mut self.snapshots {
            s.rig.name = name.to_string();
            if let Some(c) = color {
                s.rig.color = c.to_string();
            }
            if let Some(cs) = clear_spillover {
                s.rig.clear_spillover = cs;
            }
        }
    }

    pub fn mark_saved(&mut self, saved: Rig) {
        self.original = saved.clone();
        self.comparing_original = false;
        self.saved_cursor = Some(self.cursor);
        self.dirty = false;
        if let Some(curr) = self.snapshots.get_mut(self.cursor) {
            curr.rig = saved;
        }
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor + 1 < self.snapshots.len()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn is_comparing_original(&self) -> bool {
        self.comparing_original
    }

    pub fn entries(&self) -> Vec<HistoryEntry> {
        self.snapshots
            .iter()
            .enumerate()
            .map(|(i, s)| HistoryEntry {
                index: i,
                label: s.label.clone(),
                timestamp: s.timestamp,
                is_current: i == self.cursor,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_undo_redo_and_coalesce() {
        let r0 = Rig::new_empty("Base");
        let mut h = RigHistory::new(r0);
        assert!(!h.can_undo());

        let mut r1 = Rig::new_empty("Base");
        r1.tempo_bpm = 125.0;
        h.push("Tempo 125", Some("tempo".into()), r1);

        let mut r2 = Rig::new_empty("Base");
        r2.tempo_bpm = 130.0;
        h.push("Tempo 130", Some("tempo".into()), r2);

        // Coalesced into 1 edit step + initial
        assert_eq!(h.entries().len(), 2);
        let undone = h.undo().unwrap();
        assert_eq!(undone.tempo_bpm, 120.0);
        assert!(h.can_redo());
        let redone = h.redo().unwrap();
        assert_eq!(redone.tempo_bpm, 130.0);
    }

    #[test]
    fn test_saved_cursor_and_from_draft() {
        let mut r0 = Rig::new_empty("Clean");
        r0.tempo_bpm = 110.0;
        let mut r1 = r0.clone();
        r1.tempo_bpm = 128.0;

        let mut h = RigHistory::from_draft(r0.clone(), r1.clone());
        assert!(h.is_dirty());
        assert!(h.can_undo());
        assert_eq!(h.current_edited_rig().tempo_bpm, 128.0);
        // A/B compare toggles to original without losing current_edited_rig
        assert_eq!(h.toggle_compare().tempo_bpm, 110.0);
        assert_eq!(h.current_edited_rig().tempo_bpm, 128.0);

        // Undo back to saved clears dirty
        let undone = h.undo().unwrap();
        assert_eq!(undone.tempo_bpm, 110.0);
        assert!(!h.is_dirty());

        // Redo restores dirty; mark_saved clears dirty at cursor 1
        h.redo();
        assert!(h.is_dirty());
        h.mark_saved(r1.clone());
        assert!(!h.is_dirty());

        // Edit again then undo back to saved cursor 1 clears dirty!
        let mut r2 = r1.clone();
        r2.tempo_bpm = 140.0;
        h.push("Tempo 140", Some("tempo".into()), r2);
        assert!(h.is_dirty());
        h.undo();
        assert!(!h.is_dirty());
    }
}
