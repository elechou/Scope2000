mod history;
pub mod panel;
pub mod text_match;

pub use history::StateHistory;

use std::cmp::Ordering;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};

use crate::source::{CAL_READ_MAX, ParamWrite, ReadTarget, ValueRead, VarDescriptor};

const VALUE_FLASH_DURATION: Duration = Duration::from_millis(800);

/// A table of live values. Each one refreshes at its own pace, also when two
/// of them show the same variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectorView {
    Controller,
    Dataframe(egui_tiles::TileId),
}

/// What a view shows and how often it is polled (`None` = only on request).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewSchedule {
    pub view: InspectorView,
    pub interval_ms: Option<u64>,
    /// Indexes into `InspectorState::descriptors`, each once.
    pub vars: Vec<usize>,
}

/// A value and when it arrived from the device.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub value: f64,
    pub read_at: DateTime<Local>,
}

/// What a view currently shows for one variable.
#[derive(Default, Clone, Copy)]
struct ShownValue {
    /// `None` until the first reading taken for this view.
    reading: Option<Reading>,
    flashed_at: Option<Instant>,
}

#[derive(Debug, Clone)]
pub enum DescriptorEntry {
    Var {
        label: String,
        full_name: String,
        index: usize,
    },
    Group {
        label: String,
        full_name: String,
        members: Vec<DescriptorEntry>,
    },
}

impl DescriptorEntry {
    fn label(&self) -> &str {
        match self {
            Self::Var { label, .. } | Self::Group { label, .. } => label,
        }
    }

    fn full_name(&self) -> &str {
        match self {
            Self::Var { full_name, .. } | Self::Group { full_name, .. } => full_name,
        }
    }

    pub fn flatten_names(&self, out: &mut Vec<String>) {
        match self {
            Self::Var { full_name, .. } => out.push(full_name.clone()),
            Self::Group { members, .. } => {
                for member in members {
                    member.flatten_names(out);
                }
            }
        }
    }
}

/// One Variable Controller row.
#[derive(Debug, Clone)]
pub struct WatchEntry {
    pub var_name: String,
    /// Index into `InspectorState::descriptors`, or `None` while the variable
    /// is missing from the enumerated catalog (dangling).
    pub descriptor_index: Option<usize>,
    /// Display row (the table allows empty rows in between).
    pub row: usize,
    pub write_buf: String,
    pub write_history: Vec<String>,
}

#[derive(Default)]
pub struct InspectorState {
    pub entries: Vec<DescriptorEntry>,
    pub system_entries: Vec<DescriptorEntry>,
    pub descriptors: Vec<VarDescriptor>,
    /// Name lookup into `descriptors`, rebuilt with every catalog.
    descriptor_indices: HashMap<String, usize>,
    /// Variable Controller entries, sorted by row.
    pub watch_vars: Vec<WatchEntry>,
    pub state_history: StateHistory,
    pub history_panel: history::HistoryPanel,
    /// Row whose value-write popup is currently open.
    pub active_write_popup: Option<usize>,
    /// Newest reading of each variable, whichever read it came from; `None` if
    /// the device never answered for it. The tables show [`Self::shown`]
    /// instead.
    latest: Vec<Option<Reading>>,
    /// Keyed by descriptor so a highlight follows the variable across rows.
    views: HashMap<InspectorView, HashMap<usize, ShownValue>>,
}

impl InspectorState {
    pub fn set_descriptors(&mut self, descriptors: Vec<VarDescriptor>) {
        self.entries = build_descriptor_tree_filtered(&descriptors, VarDescriptor::is_user);
        self.system_entries =
            build_descriptor_tree_filtered(&descriptors, |descriptor| !descriptor.is_user());
        self.latest = vec![None; descriptors.len()];
        self.views.clear();
        self.descriptor_indices.clear();
        for (index, descriptor) in descriptors.iter().enumerate() {
            self.descriptor_indices
                .entry(descriptor.name.clone())
                .or_insert(index);
        }
        self.descriptors = descriptors;

        // A variable the new catalog no longer has keeps its row; the table
        // shows it as dangling until it returns or is cleared.
        for watch in &mut self.watch_vars {
            watch.descriptor_index = self.descriptor_indices.get(&watch.var_name).copied();
        }
        if let Some(active_row) = self.active_write_popup
            && !self
                .watch_vars
                .iter()
                .any(|watch| watch.row == active_row && watch.descriptor_index.is_some())
        {
            self.active_write_popup = None;
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Drop everything restored from a project workspace, keeping the catalog.
    pub fn clear_workspace_refs(&mut self) {
        self.watch_vars.clear();
        self.state_history = StateHistory::default();
        self.history_panel = history::HistoryPanel::default();
        self.active_write_popup = None;
    }

    /// Remove Variable Controller rows, along with any state that only made
    /// sense for them. Returns how many were removed.
    pub fn remove_watches(&mut self, remove: impl Fn(&WatchEntry) -> bool) -> usize {
        let before = self.watch_vars.len();
        self.watch_vars.retain(|watch| !remove(watch));
        let removed = before - self.watch_vars.len();
        if removed > 0 {
            self.watch_list_changed();
            if let Some(active_row) = self.active_write_popup
                && !self.watch_vars.iter().any(|watch| watch.row == active_row)
            {
                self.active_write_popup = None;
            }
        }
        removed
    }

    pub fn index_by_name(&self, name: &str) -> Option<usize> {
        self.descriptor_indices.get(name).copied()
    }

    pub fn descriptor_by_name(&self, name: &str) -> Option<&VarDescriptor> {
        self.descriptors.get(self.index_by_name(name)?)
    }

    pub fn has_variable(&self, name: &str) -> bool {
        self.descriptor_indices.contains_key(name)
    }

    /// The newest reading from the device, or `None` if it was never read.
    pub fn measured(&self, index: usize) -> Option<Reading> {
        self.latest.get(index).copied().flatten()
    }

    /// Whether the variable accepts parameter writes. Everything else is
    /// observable only.
    pub fn is_writable_index(&self, index: usize) -> bool {
        self.descriptors
            .get(index)
            .is_some_and(VarDescriptor::is_parameter)
    }

    pub fn is_system_variable_index(&self, index: usize) -> bool {
        self.descriptors
            .get(index)
            .is_some_and(|descriptor| !descriptor.is_user())
    }

    pub fn is_system_variable_name(&self, name: &str) -> bool {
        self.descriptor_by_name(name)
            .is_some_and(|descriptor| !descriptor.is_user())
    }

    pub fn value_by_name(&self, name: &str) -> Option<f64> {
        self.index_by_name(name)
            .and_then(|index| self.measured(index))
            .map(|reading| reading.value)
    }

    /// Declare which variables each view shows. Values already on screen stay.
    pub fn set_views(&mut self, schedules: &[ViewSchedule]) {
        let unchanged = self.views.len() == schedules.len()
            && schedules.iter().all(|schedule| {
                self.views.get(&schedule.view).is_some_and(|shown| {
                    shown.len() == schedule.vars.len()
                        && schedule.vars.iter().all(|index| shown.contains_key(index))
                })
            });
        if unchanged {
            return;
        }
        let old = std::mem::take(&mut self.views);
        self.views = schedules
            .iter()
            .map(|schedule| {
                let shown = old.get(&schedule.view);
                let vars = schedule
                    .vars
                    .iter()
                    .map(|&index| {
                        let shown = shown.and_then(|shown| shown.get(&index)).copied();
                        (index, shown.unwrap_or_default())
                    })
                    .collect();
                (schedule.view, vars)
            })
            .collect();
    }

    /// What `view` shows: the last reading taken for it or, until there is
    /// one, the newest from any read.
    pub fn shown(&self, view: InspectorView, index: usize) -> Option<Reading> {
        self.views
            .get(&view)
            .and_then(|vars| vars.get(&index)?.reading)
            .or_else(|| self.measured(index))
    }

    fn flash(&mut self, view: InspectorView, index: usize) {
        let vars = self.views.entry(view).or_default();
        vars.entry(index).or_default().flashed_at = Some(Instant::now());
    }

    /// Time since the value last changed in `view`, while its highlight is
    /// still fading out.
    pub(crate) fn flash_age(&self, view: InspectorView, index: usize) -> Option<Duration> {
        let age = self.views.get(&view)?.get(&index)?.flashed_at?.elapsed();
        (age < VALUE_FLASH_DURATION).then_some(age)
    }

    /// Store the values of a read, and show them in the views it was
    /// `target`ed at.
    pub fn update_values(
        &mut self,
        indexes: &[usize],
        values: Vec<u32>,
        target: &ReadTarget,
        read_at: DateTime<Local>,
    ) {
        let now = Instant::now();
        for (&index, bits) in indexes.iter().zip(values.into_iter()) {
            let Some(descriptor) = self.descriptors.get(index) else {
                continue;
            };
            let Some(value) = descriptor.var.ty.decode(&bits.to_le_bytes()) else {
                continue;
            };
            let reading = Reading { value, read_at };
            for (view, vars) in &mut self.views {
                let targeted = match target {
                    ReadTarget::AllViews => true,
                    ReadTarget::Views(views) => views.contains(view),
                };
                if targeted && let Some(shown) = vars.get_mut(&index) {
                    // Compare bits: a steady NaN must not flash on every poll.
                    if shown
                        .reading
                        .is_some_and(|old| old.value.to_bits() != value.to_bits())
                    {
                        shown.flashed_at = Some(now);
                    }
                    shown.reading = Some(reading);
                }
            }
            if let Some(latest) = self.latest.get_mut(index) {
                *latest = Some(reading);
            }
        }
    }

    /// Split a read of `indexes` into requests the CAL service accepts.
    pub fn read_batches(&self, indexes: &[usize]) -> Vec<Vec<ValueRead>> {
        indexes
            .chunks(CAL_READ_MAX)
            .map(|chunk| {
                chunk
                    .iter()
                    .filter_map(|&descriptor_index| {
                        self.descriptors
                            .get(descriptor_index)
                            .map(|descriptor| ValueRead {
                                descriptor_index,
                                var: descriptor.var,
                            })
                    })
                    .collect()
            })
            .filter(|batch: &Vec<ValueRead>| !batch.is_empty())
            .collect()
    }

    pub fn param_write_for(&self, descriptor_index: usize, value: f64) -> Option<ParamWrite> {
        let descriptor = self.descriptors.get(descriptor_index)?;
        if !descriptor.is_parameter() {
            return None;
        }
        Some(ParamWrite {
            var: descriptor.var,
            value_bits: descriptor.var.ty.encode_value_bits(value),
        })
    }
}

#[cfg(test)]
pub fn build_descriptor_tree(descriptors: &[VarDescriptor]) -> Vec<DescriptorEntry> {
    build_descriptor_tree_filtered(descriptors, |_| true)
}

fn build_descriptor_tree_filtered(
    descriptors: &[VarDescriptor],
    include: impl Fn(&VarDescriptor) -> bool,
) -> Vec<DescriptorEntry> {
    let mut root = Vec::<DescriptorEntry>::new();
    for (index, descriptor) in descriptors.iter().enumerate() {
        if include(descriptor) {
            insert_descriptor(&mut root, &descriptor.name, index);
        }
    }
    sort_descriptor_entries(&mut root);
    root
}

fn sort_descriptor_entries(entries: &mut [DescriptorEntry]) {
    for entry in entries.iter_mut() {
        if let DescriptorEntry::Group { members, .. } = entry {
            sort_descriptor_entries(members);
        }
    }
    entries.sort_by(compare_descriptor_entries);
}

fn compare_descriptor_entries(left: &DescriptorEntry, right: &DescriptorEntry) -> Ordering {
    natural_descriptor_cmp(left.label(), right.label())
        .then_with(|| natural_descriptor_cmp(left.full_name(), right.full_name()))
}

pub(crate) fn natural_descriptor_cmp(left: &str, right: &str) -> Ordering {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let mut left_offset = 0;
    let mut right_offset = 0;

    while left_offset < left.len() && right_offset < right.len() {
        let left_token = next_sort_token(left, left_offset);
        let right_token = next_sort_token(right, right_offset);

        match left_token.cmp_value(right_token) {
            Ordering::Equal => {
                left_offset = left_token.end;
                right_offset = right_token.end;
            }
            ordering => return ordering,
        }
    }

    left.len().cmp(&right.len())
}

#[derive(Clone, Copy)]
struct SortToken<'a> {
    class: SortTokenClass,
    bytes: &'a [u8],
    end: usize,
}

impl SortToken<'_> {
    fn cmp_value(self, other: Self) -> Ordering {
        self.class
            .cmp(&other.class)
            .then_with(|| match (self.class, other.class) {
                (SortTokenClass::Digit, SortTokenClass::Digit) => {
                    compare_digit_runs(self.bytes, other.bytes)
                }
                (SortTokenClass::Letter, SortTokenClass::Letter) => {
                    compare_ascii_case_insensitive(self.bytes, other.bytes)
                }
                _ => self.bytes.cmp(other.bytes),
            })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SortTokenClass {
    Digit,
    Letter,
    Other,
}

fn next_sort_token(bytes: &[u8], offset: usize) -> SortToken<'_> {
    let start = if bytes[offset] == b'['
        && offset + 1 < bytes.len()
        && bytes[offset + 1].is_ascii_digit()
    {
        offset + 1
    } else {
        offset
    };
    let class = sort_token_class(bytes[start]);
    let mut end = start + 1;
    while end < bytes.len() && sort_token_class(bytes[end]) == class {
        end += 1;
    }
    let value_end = end;
    if start != offset && end < bytes.len() && bytes[end] == b']' {
        end += 1;
    }

    SortToken {
        class,
        bytes: &bytes[start..value_end],
        end,
    }
}

fn sort_token_class(byte: u8) -> SortTokenClass {
    if byte.is_ascii_digit() {
        SortTokenClass::Digit
    } else if byte.is_ascii_alphabetic() {
        SortTokenClass::Letter
    } else {
        SortTokenClass::Other
    }
}

fn compare_digit_runs(left: &[u8], right: &[u8]) -> Ordering {
    let left_digits = trim_leading_zeroes(left);
    let right_digits = trim_leading_zeroes(right);
    left_digits
        .len()
        .cmp(&right_digits.len())
        .then_with(|| left_digits.cmp(right_digits))
        .then_with(|| left.len().cmp(&right.len()))
}

fn trim_leading_zeroes(bytes: &[u8]) -> &[u8] {
    let trimmed = bytes
        .iter()
        .position(|byte| *byte != b'0')
        .map(|pos| &bytes[pos..])
        .unwrap_or(&[]);
    if trimmed.is_empty() { b"0" } else { trimmed }
}

fn compare_ascii_case_insensitive(left: &[u8], right: &[u8]) -> Ordering {
    left.iter()
        .map(u8::to_ascii_lowercase)
        .cmp(right.iter().map(u8::to_ascii_lowercase))
        .then_with(|| left.cmp(right))
}

#[derive(Debug)]
struct PathPart<'a> {
    label: &'a str,
    full_name: String,
}

fn insert_descriptor(entries: &mut Vec<DescriptorEntry>, name: &str, index: usize) {
    let parts = descriptor_path(name);
    if parts.is_empty() {
        entries.push(DescriptorEntry::Var {
            label: name.to_owned(),
            full_name: name.to_owned(),
            index,
        });
        return;
    }
    insert_parts(entries, &parts, index);
}

fn descriptor_path(name: &str) -> Vec<PathPart<'_>> {
    let bytes = name.as_bytes();
    let mut parts = Vec::new();
    let mut prefix = String::new();
    let mut offset = 0;
    while offset < bytes.len() {
        if bytes[offset] == b'.' {
            offset += 1;
            continue;
        }
        let start = offset;
        let is_index = bytes[offset] == b'[';
        if is_index {
            offset += 1;
            while offset < bytes.len() && bytes[offset] != b']' {
                offset += 1;
            }
            if offset < bytes.len() {
                offset += 1;
            }
        } else {
            while offset < bytes.len() && bytes[offset] != b'.' && bytes[offset] != b'[' {
                offset += 1;
            }
        }
        let label = &name[start..offset];
        if label.is_empty() {
            continue;
        }
        if !prefix.is_empty() && !is_index {
            prefix.push('.');
        }
        prefix.push_str(label);
        parts.push(PathPart {
            label,
            full_name: prefix.clone(),
        });
    }
    parts
}

fn insert_parts(entries: &mut Vec<DescriptorEntry>, parts: &[PathPart<'_>], index: usize) {
    let label = parts[0].label.to_owned();
    let full_name = parts[0].full_name.clone();

    if parts.len() == 1 {
        entries.push(DescriptorEntry::Var {
            label,
            full_name,
            index,
        });
        return;
    }

    let group_index = entries.iter().position(|entry| {
        matches!(
            entry,
            DescriptorEntry::Group {
                full_name: existing,
                ..
            } if existing == &full_name
        )
    });
    let group_index = match group_index {
        Some(group_index) => group_index,
        None => {
            entries.push(DescriptorEntry::Group {
                label,
                full_name: full_name.clone(),
                members: Vec::new(),
            });
            entries.len() - 1
        }
    };

    if let DescriptorEntry::Group { members, .. } = &mut entries[group_index] {
        insert_parts(members, &parts[1..], index);
    }
}

/// Descriptors for tests that need a catalog but no device.
#[cfg(test)]
pub(crate) mod test_support {
    use super::{InspectorState, Reading};
    use crate::source::{VarDescriptor, VarRef, VarType};

    fn descriptor(name: String, ty: VarType, kind: u16) -> VarDescriptor {
        VarDescriptor {
            name,
            var: VarRef { addr: 0x1000, ty },
            kind,
            prescaler: 1,
        }
    }

    impl InspectorState {
        /// Pretend the device answered with `values`; `None` was never read.
        pub fn set_latest(&mut self, values: &[Option<f64>]) {
            let read_at = chrono::DateTime::UNIX_EPOCH.into();
            self.latest = values
                .iter()
                .map(|value| value.map(|value| Reading { value, read_at }))
                .collect();
        }
    }

    /// A user parameter: writable and observable.
    pub fn param_of(name: impl Into<String>, ty: VarType) -> VarDescriptor {
        descriptor(name.into(), ty, 0x0007)
    }

    pub fn param(name: impl Into<String>) -> VarDescriptor {
        param_of(name, VarType::F32)
    }

    /// A user variable the device does not accept writes for.
    pub fn read_only(name: impl Into<String>) -> VarDescriptor {
        descriptor(name.into(), VarType::F32, 0x0006)
    }

    /// A platform variable (USER bit clear).
    pub fn system(name: impl Into<String>) -> VarDescriptor {
        descriptor(name.into(), VarType::F32, 0x0002)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{VarRef, VarType};

    fn descriptor(name: &str) -> VarDescriptor {
        descriptor_with_kind(name, 0)
    }

    fn descriptor_with_kind(name: &str, kind: u16) -> VarDescriptor {
        VarDescriptor {
            name: name.to_owned(),
            var: VarRef {
                addr: 0,
                ty: VarType::F32,
            },
            kind,
            prescaler: 1,
        }
    }

    #[test]
    fn descriptor_tree_groups_dot_names() {
        let tree = build_descriptor_tree(&[
            descriptor("plant.current_a"),
            descriptor("plant.current_b"),
            descriptor("status"),
        ]);
        assert_eq!(tree.len(), 2);
        let DescriptorEntry::Group { members, .. } = &tree[0] else {
            panic!("first entry should be a group");
        };
        assert_eq!(members.len(), 2);
    }

    #[test]
    fn descriptor_tree_groups_array_indexes() {
        let tree = build_descriptor_tree(&[
            descriptor("offset[0]"),
            descriptor("offset[1]"),
            descriptor("offset[2]"),
            descriptor("trace.err[0]"),
            descriptor("trace.err[1]"),
        ]);

        let DescriptorEntry::Group {
            label,
            full_name,
            members,
        } = &tree[0]
        else {
            panic!("offset should be a group");
        };
        assert_eq!(label, "offset");
        assert_eq!(full_name, "offset");
        assert_eq!(members.len(), 3);
        assert!(matches!(
            &members[0],
            DescriptorEntry::Var {
                label,
                full_name,
                ..
            } if label == "[0]" && full_name == "offset[0]"
        ));

        let DescriptorEntry::Group { members, .. } = &tree[1] else {
            panic!("trace should be a group");
        };
        let DescriptorEntry::Group {
            label,
            full_name,
            members,
        } = &members[0]
        else {
            panic!("trace.err should be a group");
        };
        assert_eq!(label, "err");
        assert_eq!(full_name, "trace.err");
        assert_eq!(members.len(), 2);
    }

    #[test]
    fn descriptor_tree_sorts_root_and_group_members_naturally() {
        let tree = build_descriptor_tree(&[
            descriptor("motor.z"),
            descriptor("10_global"),
            descriptor("motor.a10"),
            descriptor("alpha"),
            descriptor("2_global"),
            descriptor("motor.a2"),
            descriptor("motor.a1"),
            descriptor("1_global"),
        ]);

        let mut names = Vec::new();
        for entry in &tree {
            entry.flatten_names(&mut names);
        }

        assert_eq!(
            names,
            [
                "1_global",
                "2_global",
                "10_global",
                "alpha",
                "motor.a1",
                "motor.a2",
                "motor.a10",
                "motor.z"
            ]
        );
    }

    #[test]
    fn descriptor_tree_sorts_array_indexes_numerically() {
        let tree = build_descriptor_tree(&[
            descriptor("offset[10]"),
            descriptor("offset[2]"),
            descriptor("offset[0]"),
            descriptor("offset[1]"),
        ]);

        let DescriptorEntry::Group { members, .. } = &tree[0] else {
            panic!("offset should be a group");
        };
        let labels: Vec<_> = members.iter().map(DescriptorEntry::label).collect();

        assert_eq!(labels, ["[0]", "[1]", "[2]", "[10]"]);
    }

    #[test]
    fn inspector_separates_user_and_system_trees() {
        let mut state = InspectorState::default();
        state.set_descriptors(vec![
            descriptor_with_kind("sys_state", 0x0002),
            descriptor_with_kind("offset[0]", 0x0007),
            descriptor_with_kind("offset[1]", 0x0007),
        ]);

        let mut user_names = Vec::new();
        for entry in &state.entries {
            entry.flatten_names(&mut user_names);
        }
        let mut system_names = Vec::new();
        for entry in &state.system_entries {
            entry.flatten_names(&mut system_names);
        }

        assert_eq!(user_names, ["offset[0]", "offset[1]"]);
        assert_eq!(system_names, ["sys_state"]);
        assert!(state.is_system_variable_name("sys_state"));
        assert!(state.is_system_variable_index(0));
        assert!(!state.is_system_variable_name("offset[0]"));
    }

    #[test]
    fn read_batches_resolve_descriptor_indexes() {
        let mut state = InspectorState::default();
        state.set_descriptors(vec![
            descriptor("a"),
            descriptor("b"),
            descriptor("c"),
            descriptor("d"),
        ]);
        let batches = state.read_batches(&[0, 1, 3]);
        assert_eq!(batches.len(), 1);
        let indexes: Vec<_> = batches[0]
            .iter()
            .map(|read| read.descriptor_index)
            .collect();
        assert_eq!(indexes, vec![0, 1, 3]);
    }

    #[test]
    fn read_batches_respect_the_native_request_limit() {
        let mut state = InspectorState::default();
        state.set_descriptors((0..70).map(|i| descriptor(&format!("v{i}"))).collect());
        let indexes: Vec<usize> = (0..70).collect();
        let sizes: Vec<_> = state.read_batches(&indexes).iter().map(Vec::len).collect();
        assert_eq!(sizes, vec![32, 32, 6]);
        assert!(state.read_batches(&[]).is_empty());
    }

    #[test]
    fn set_descriptors_keeps_missing_controller_rows_as_dangling() {
        let mut state = InspectorState::default();
        state.set_descriptors(vec![descriptor("a"), descriptor("b")]);
        state.watch_vars.push(WatchEntry {
            var_name: "b".to_owned(),
            descriptor_index: Some(1),
            row: 4,
            write_buf: "1.0".to_owned(),
            write_history: vec!["2".to_owned()],
        });
        state.active_write_popup = Some(4);
        state.set_descriptors(vec![descriptor("a")]);
        assert_eq!(state.watch_vars[0].descriptor_index, None);
        assert_eq!(state.watch_vars[0].row, 4);
        assert_eq!(state.watch_vars[0].write_history, ["2"]);
        assert_eq!(state.active_write_popup, None);

        state.set_descriptors(vec![descriptor("b"), descriptor("a")]);
        assert_eq!(state.watch_vars[0].descriptor_index, Some(0));
    }
}
