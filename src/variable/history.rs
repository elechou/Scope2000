use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use super::{InspectorState, WatchEntry};
use crate::app::state::WorkspaceState;
use crate::source::VarDescriptor;

pub(super) const LIMIT: usize = 10;

// Full names survive reordering, temporary removal and a re-enumerated catalog.
// Keep text so intermediate edits (e.g. "1e-") and empty cells never become zero.
pub(super) type Snapshot = BTreeMap<String, String>;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StateHistory {
    // The last submitted state is independent of any editable column.
    current: Snapshot,
    // Persist the row switches by name, independent of row and catalog order.
    pub(super) selected: BTreeSet<String>,
    pinned: Vec<Column>,
    recent: Vec<Column>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(from = "StoredColumn")]
struct Column {
    values: Snapshot,
    note: String,
    age: usize,
}

// Older workspaces stored each column as a bare variable map. A variable
// called "note" or "values" must still load as a variable.
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredColumn {
    Annotated {
        values: Snapshot,
        note: String,
        age: usize,
    },
    Legacy(Snapshot),
}

impl From<StoredColumn> for Column {
    fn from(stored: StoredColumn) -> Self {
        match stored {
            StoredColumn::Annotated { values, note, age } => Self { values, note, age },
            StoredColumn::Legacy(values) => Self {
                values,
                ..Default::default()
            },
        }
    }
}

#[derive(Default)]
pub struct HistoryPanel {
    pub(super) open: bool,
    pub(super) reveal_column: Option<usize>,
    /// Width chosen by dragging the right edge; None = as wide as fits.
    pub(crate) width: Option<f32>,
}

pub(super) fn parse_finite_f64(text: &str) -> Option<f64> {
    let value = text.trim().parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

fn numeric_key(value: f64) -> u64 {
    let norm = if value == 0.0 { 0.0 } else { value };
    norm.to_bits()
}

pub(super) fn dedup_write_history(history: &mut Vec<String>) {
    let mut seen_numbers = HashSet::new();
    let mut seen_raw = HashSet::new();
    let mut deduped = Vec::with_capacity(history.len());
    for entry in history.drain(..) {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let unique = match parse_finite_f64(trimmed) {
            Some(value) => seen_numbers.insert(numeric_key(value)),
            None => seen_raw.insert(trimmed.to_owned()),
        };
        if unique {
            deduped.push(trimmed.to_owned());
        }
    }
    *history = deduped;
}

pub(super) fn record_write_history(history: &mut Vec<String>, raw_input: &str, value: f64) {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return;
    }
    history.retain(|existing| {
        parse_finite_f64(existing).map_or(existing.trim() != trimmed, |v| {
            numeric_key(v) != numeric_key(value)
        })
    });
    history.insert(0, trimmed.to_owned());
    dedup_write_history(history);
}

impl StateHistory {
    pub(super) fn pin_count(&self) -> usize {
        self.pinned.len()
    }

    fn entry(&self, index: usize) -> Option<&Column> {
        if index < self.pinned.len() {
            self.pinned.get(index)
        } else {
            self.recent.get(index - self.pinned.len())
        }
    }

    pub(super) fn column(&self, index: usize) -> Option<&Snapshot> {
        self.entry(index).map(|c| &c.values)
    }

    pub(super) fn note(&self, index: usize) -> &str {
        self.entry(index).map_or("", |c| &c.note)
    }

    pub(super) fn can_pin(&self, index: usize) -> bool {
        self.entry(index)
            .is_some_and(|c| !c.values.is_empty() || !c.note.trim().is_empty())
    }

    fn entry_mut(&mut self, index: usize) -> &mut Column {
        if index < self.pinned.len() {
            &mut self.pinned[index]
        } else {
            let slot = index - self.pinned.len();
            if self.recent.len() <= slot {
                self.recent.resize_with(slot + 1, Column::default);
            }
            &mut self.recent[slot]
        }
    }

    pub(super) fn set_note(&mut self, index: usize, text: String) {
        self.entry_mut(index).note = text;
    }

    pub(super) fn edit(&mut self, index: usize, name: &str, text: String) {
        let column = &mut self.entry_mut(index).values;
        if text.trim().is_empty() {
            column.remove(name);
        } else {
            column.insert(name.to_owned(), text);
        }
    }

    fn prepend(&mut self, snapshot: Column) {
        self.recent.insert(0, snapshot);
        self.recent.truncate(LIMIT);
    }

    pub(super) fn toggle_pin(&mut self, index: usize) -> Option<usize> {
        if index < self.pinned.len() {
            let mut column = self.pinned.remove(index);
            column.age = 0;
            self.prepend(column);
            Some(self.pinned.len())
        } else if self.can_pin(index) {
            let column = self.recent.remove(index - self.pinned.len());
            self.pinned.insert(0, column);
            Some(0)
        } else {
            None
        }
    }

    /// Apply changes the baseline for the next input without advancing the book.
    pub(super) fn update_current(
        &mut self,
        descriptors: &[VarDescriptor],
        writes: &[(usize, f64)],
    ) {
        for &(index, value) in writes {
            self.current
                .insert(descriptors[index].name.clone(), value.to_string());
        }
    }

    /// Only a submission from the controller's Value popup creates a column.
    pub(super) fn record(&mut self, descriptors: &[VarDescriptor], writes: &[(usize, f64)]) {
        if writes.is_empty() {
            return;
        }
        self.update_current(descriptors, writes);
        // Pinning a newer column changes indices but must not extend older lifetimes.
        self.recent.retain_mut(|column| {
            column.age = column.age.saturating_add(1);
            column.age < LIMIT
        });
        self.prepend(Column {
            values: self.current.clone(),
            ..Default::default()
        });
    }
}

impl InspectorState {
    pub(crate) fn watch_list_changed(&mut self) {
        let names: HashSet<_> = self
            .watch_vars
            .iter()
            .map(|w| w.var_name.as_str())
            .collect();
        self.state_history
            .selected
            .retain(|name| names.contains(name.as_str()));
        self.state_history
            .current
            .retain(|name, _| names.contains(name.as_str()));
    }

    /// Rebuild the Variable Controller from a saved workspace. Variables the
    /// catalog does not have keep their row and history as dangling entries.
    pub(crate) fn restore_controller(&mut self, workspace: &WorkspaceState) {
        self.watch_vars.clear();
        let mut seen = HashSet::new();
        let mut next_row = 0;
        for entry in &workspace.watch {
            if !seen.insert(&entry.var_name) {
                continue;
            }
            let descriptor_index = self.index_by_name(&entry.var_name);
            let row = entry.row.unwrap_or(next_row);
            next_row = next_row.max(row + 1);
            let mut write_history = entry.write_history.clone();
            dedup_write_history(&mut write_history);
            self.watch_vars.push(WatchEntry {
                var_name: entry.var_name.clone(),
                descriptor_index,
                row,
                write_buf: String::new(),
                write_history,
            });
        }
        self.watch_vars.sort_by_key(|w| w.row);
        self.active_write_popup = None;
        self.history_panel = HistoryPanel {
            width: workspace.layout.history_book_width,
            ..Default::default()
        };
        self.state_history = workspace.state_history.clone();
        self.state_history.recent.truncate(LIMIT);
        self.watch_list_changed();
    }

    // Resolve at Apply time in controller order, including rows scrolled out of view.
    pub(super) fn planned_writes(&self, index: usize) -> Vec<(usize, f64)> {
        let Some(column) = self.state_history.column(index) else {
            return Vec::new();
        };
        self.watch_vars
            .iter()
            .filter_map(|watch| {
                let descriptor_index = watch.descriptor_index?;
                if !self.state_history.selected.contains(&watch.var_name)
                    || !self.is_writable_index(descriptor_index)
                {
                    return None;
                }
                let value = parse_finite_f64(column.get(&watch.var_name)?)?;
                Some((descriptor_index, value))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use chrono::Local;

    use super::*;
    use crate::app::state::WatchRef;
    use crate::source::ReadTarget;
    use crate::variable::test_support::{param, read_only};

    fn defs() -> Vec<VarDescriptor> {
        ["motor.a", "motor.b", "motor.c"]
            .into_iter()
            .map(param)
            .collect()
    }

    #[test]
    fn manual_state_is_independent_of_firmware_and_edits() {
        let defs = defs();
        let mut state = InspectorState::default();
        state.set_descriptors(defs.to_vec());
        state.update_values(
            &[0],
            vec![9f32.to_bits()],
            &ReadTarget::AllViews,
            Local::now(),
        );
        assert!(state.state_history.column(0).is_none());
        state.state_history.record(&defs, &[(1, 0.)]);
        state.update_values(
            &[1],
            vec![42f32.to_bits()],
            &ReadTarget::AllViews,
            Local::now(),
        );
        let h = &mut state.state_history;
        assert!(!h.column(0).unwrap().contains_key("motor.a"));
        h.edit(0, "motor.b", "8".into());
        h.record(&defs, &[(0, 2.)]);
        assert_eq!(h.column(0).unwrap()["motor.b"], "0");
        assert_eq!(h.column(1).unwrap()["motor.b"], "8");
        h.toggle_pin(1);
        for value in 1..=11 {
            h.record(&defs, &[(0, value as f64)]);
        }
        assert_eq!(h.column(0).unwrap()["motor.b"], "8");
        assert_eq!(h.column(1).unwrap()["motor.a"], "11");
        assert_eq!(h.column(10).unwrap()["motor.a"], "2");
        assert!(h.column(11).is_none());
        h.toggle_pin(0);
        assert_eq!(h.pin_count(), 0);
        assert_eq!(h.column(0).unwrap()["motor.b"], "8");
        assert!(h.column(10).is_none());
    }

    #[test]
    fn notes_move_with_pins_and_unpin_restarts_ten_inputs() {
        let defs = defs();
        let mut h = StateHistory::default();
        h.record(&defs, &[(0, 7.)]);
        h.set_note(0, "first".into());
        for n in 1..=8 {
            h.record(&defs, &[(0, n as f64)]);
        }
        assert_eq!(h.toggle_pin(8), Some(0));
        h.set_note(1, "second".into());
        // Newly pinned column moves to the leftmost pinned slot.
        assert_eq!(h.toggle_pin(1), Some(0));
        assert_eq!((h.note(0), h.note(1)), ("second", "first"));
        // Unpinning moves the column to the leftmost unpinned slot.
        assert_eq!(h.toggle_pin(1), Some(1));
        assert_eq!(h.pin_count(), 1);
        assert_eq!((h.note(0), h.note(1)), ("second", "first"));
        for n in 1..=9 {
            h.record(&defs, &[(0, n as f64)]);
        }
        assert_eq!(h.note(10), "first");
        assert_eq!(h.toggle_pin(1), Some(0));
        let mut h: StateHistory = toml::from_str(&toml::to_string_pretty(&h).unwrap()).unwrap();
        h.record(&defs, &[(0, 10.)]);
        assert_eq!(h.note(1), "second");
        assert!(!h.recent.iter().any(|c| c.note == "first"));
    }

    #[test]
    fn restore_controller_deduplicates_write_history() {
        let defs = defs();
        let mut workspace = WorkspaceState::default();
        workspace.watch.push(WatchRef {
            var_name: "motor.a".into(),
            row: Some(0),
            write_history: vec![
                " 1 ".into(),
                "0".into(),
                "1.0".into(),
                "-0".into(),
                "2".into(),
                "2".into(),
                "".into(),
            ],
        });
        let mut state = InspectorState::default();
        state.set_descriptors(defs.to_vec());
        state.restore_controller(&workspace);
        assert_eq!(state.watch_vars[0].write_history, vec!["1", "0", "2"]);
    }

    #[test]
    fn legacy_columns_preserve_values_even_when_named_note() {
        let h: StateHistory = toml::from_str(
            r#"[[pinned]]
            note = "42"
            values = "1"
            [[recent]]
            "motor.a" = "34""#,
        )
        .unwrap();
        assert_eq!(h.note(0), "");
        assert_eq!(h.column(0).unwrap()["note"], "42");
        assert_eq!(h.column(1).unwrap()["motor.a"], "34");
    }

    #[test]
    fn workspace_restores_selection_and_apply_updates_only_the_baseline() {
        let mut workspace = WorkspaceState::default();
        let mut defs = defs();
        for name in ["motor.b", "motor.a", "motor.b", "motor.c"] {
            workspace.watch.push(WatchRef {
                var_name: name.into(),
                ..Default::default()
            });
        }
        let h = &mut workspace.state_history;
        h.record(&defs, &[(0, 1.), (1, 2.), (2, 3.)]);
        h.toggle_pin(0);
        h.edit(0, "motor.a", "4".into());
        h.edit(0, "motor.b", "5".into());
        h.edit(0, "motor.c", "NaN".into());
        h.selected.extend(defs.iter().map(|d| d.name.clone()));
        h.selected.insert("removed".into());
        workspace.layout.history_book_width = Some(320.0);
        let saved = toml::to_string_pretty(&workspace).unwrap();
        let mut state = InspectorState::default();
        defs.reverse();
        state.set_descriptors(defs.to_vec());
        state.restore_controller(&toml::from_str(&saved).unwrap());
        assert_eq!(state.watch_vars.len(), 3);
        assert_eq!(state.state_history.selected.len(), 3);
        assert_eq!(state.history_panel.width, Some(320.0));
        let writes = state.planned_writes(0);
        assert_eq!(writes, vec![(1, 5.), (2, 4.)]);
        state.state_history.update_current(&defs, &writes);
        assert!(state.state_history.column(1).is_none());
        state.state_history.record(&defs, &[(1, 6.)]);
        let next = state.state_history.column(1).unwrap();
        assert_eq!(next["motor.a"], "4");
        assert_eq!(next["motor.b"], "6");
        assert_eq!(next["motor.c"], "3");
        assert!(state.state_history.column(2).is_none());
        state.state_history.edit(0, "motor.b", String::new());
        assert_eq!(state.planned_writes(0), vec![(2, 4.)]);
    }

    #[test]
    fn restore_controller_preserves_dangling_watches_and_skips_them_in_planned_writes() {
        let mut workspace = WorkspaceState {
            watch: vec![
                WatchRef {
                    var_name: "motor.a".into(),
                    row: Some(0),
                    write_history: vec!["1.0".into()],
                },
                WatchRef {
                    var_name: "old.removed".into(),
                    row: Some(3),
                    write_history: vec!["9.5".into()],
                },
            ],
            ..WorkspaceState::default()
        };
        workspace.state_history.selected.insert("motor.a".into());
        workspace
            .state_history
            .selected
            .insert("old.removed".into());
        workspace.state_history.edit(0, "motor.a", "2.0".into());
        workspace.state_history.edit(0, "old.removed", "9.5".into());

        let mut state = InspectorState::default();
        state.set_descriptors(defs());
        state.restore_controller(&workspace);

        assert_eq!(state.watch_vars.len(), 2);
        assert_eq!(state.watch_vars[0].var_name, "motor.a");
        assert_eq!(state.watch_vars[0].descriptor_index, Some(0));
        assert_eq!(state.watch_vars[1].var_name, "old.removed");
        assert_eq!(state.watch_vars[1].descriptor_index, None);
        assert_eq!(state.watch_vars[1].row, 3);
        assert_eq!(state.watch_vars[1].write_history, vec!["9.5"]);
        assert_eq!(state.planned_writes(0), vec![(0, 2.0)]);
    }

    #[test]
    fn planned_writes_skip_read_only_variables() {
        let mut state = InspectorState::default();
        state.set_descriptors(vec![param("gain"), read_only("speed")]);
        let mut workspace = WorkspaceState::default();
        for name in ["gain", "speed"] {
            workspace.watch.push(WatchRef {
                var_name: name.into(),
                ..Default::default()
            });
            workspace.state_history.selected.insert(name.into());
            workspace.state_history.edit(0, name, "3".into());
        }
        state.restore_controller(&workspace);
        assert_eq!(state.planned_writes(0), vec![(0, 3.0)]);
    }
}
