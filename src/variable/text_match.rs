//! Find the catalog variables a piece of free text talks about.
//!
//! Used by "Add from Text": the operator pastes notes or an AI-written
//! measurement checklist, and every variable name it mentions is picked out
//! so the whole list can be added to a Dataframe in one go.
//!
//! Matching is deliberately literal — names are C identifiers, so they are
//! compared case-sensitively and only as whole names, never as substrings of
//! a longer identifier. A mention resolves, in this order, to:
//!
//! 1. a variable with exactly that name (`switchDuty.dutyU`);
//! 2. a struct or array with exactly that name, standing for all its members
//!    (`refCurrent_uvw` -> `.u`, `.v`, `.w`);
//! 3. the one variable or struct whose name *ends* with it (`dutyU` ->
//!    `switchDuty.dutyU`). Several candidates make the mention ambiguous and
//!    it is reported instead of guessed.
//!
//! `ptr->member` is read as `ptr.member`; when that is unknown the part after
//! the arrow is tried on its own, since the pointer is not a global name.

use std::collections::HashMap;
use std::ops::Range;

use crate::source::VarDescriptor;

/// One place in the text that names one or more variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    /// Byte range of the name inside the text.
    pub bytes: Range<usize>,
    /// The same range counted in chars (egui text cursors count chars).
    pub chars: Range<usize>,
    /// Indices into [`TextMatches::vars`]. More than one for a struct/array.
    pub vars: Vec<usize>,
}

/// A variable found in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedVar {
    /// Fully-qualified name as it appears in the Variable List.
    pub name: String,
    /// False when every mention is a single letter (`U`, `V`, `A`...): such a
    /// name is usually a phase or unit in running text, so it is offered but
    /// starts out excluded.
    pub confident: bool,
}

/// Everything [`NameIndex::find`] found, in reading order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextMatches {
    /// Non-overlapping, sorted by position.
    pub mentions: Vec<Mention>,
    /// Distinct variables in order of first mention.
    pub vars: Vec<MatchedVar>,
    /// Names that fit several variables equally well and were left alone.
    pub ambiguous: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    /// Index into the variable list.
    Leaf(usize),
    /// Index into `NameIndex::groups`.
    Group(usize),
}

enum Resolved {
    Hit(Target),
    Ambiguous,
    Unknown,
}

/// Lookup tables over one descriptor catalog.
pub struct NameIndex {
    names: Vec<String>,
    /// Struct/array members, in definition order.
    groups: Vec<Vec<usize>>,
    exact: HashMap<String, Target>,
    /// Trailing parts of every name (`b.c` and `c` for `a.b.c`). A key shared
    /// by several names keeps all of them so ambiguity can be detected.
    by_suffix: HashMap<String, Vec<Target>>,
}

impl NameIndex {
    pub fn new(vars: &[VarDescriptor]) -> Self {
        let mut index = Self {
            names: vars.iter().map(|v| v.name.clone()).collect(),
            groups: Vec::new(),
            exact: HashMap::new(),
            by_suffix: HashMap::new(),
        };

        // Variables first, so a name is never taken by a struct of the same
        // spelling regardless of definition order.
        let mut owners = vec![false; vars.len()];
        for (leaf, var) in vars.iter().enumerate() {
            // First definition wins, like `InspectorState::index_by_name`.
            let key = canonical(&var.name);
            if index.exact.contains_key(&key) {
                continue;
            }
            index.exact.insert(key, Target::Leaf(leaf));
            index.add_suffixes(&var.name, Target::Leaf(leaf));
            owners[leaf] = true;
        }

        // Every prefix before a `.` or `[` is a struct or array the variable
        // belongs to.
        for (leaf, var) in vars.iter().enumerate() {
            if !owners[leaf] {
                continue;
            }
            let name = var.name.as_str();
            for (end, _) in name.match_indices(['.', '[']) {
                let group_name = &name[..end];
                let key = canonical(group_name);
                let group = match index.exact.get(&key) {
                    Some(Target::Group(group)) => *group,
                    Some(Target::Leaf(_)) => continue,
                    None => {
                        let group = index.groups.len();
                        index.groups.push(Vec::new());
                        index.exact.insert(key, Target::Group(group));
                        index.add_suffixes(group_name, Target::Group(group));
                        group
                    }
                };
                index.groups[group].push(leaf);
            }
        }
        index
    }

    fn add_suffixes(&mut self, name: &str, target: Target) {
        for (dot, _) in name.match_indices('.') {
            let suffix = &name[dot + 1..];
            let targets = self.by_suffix.entry(canonical(suffix)).or_default();
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    }

    fn resolve(&self, key: &str) -> Resolved {
        if let Some(target) = self.exact.get(key) {
            return Resolved::Hit(*target);
        }
        match self.by_suffix.get(key).map(Vec::as_slice) {
            Some([target]) => Resolved::Hit(*target),
            Some(_) => Resolved::Ambiguous,
            None => Resolved::Unknown,
        }
    }

    /// Scan `text` for variable names.
    pub fn find(&self, text: &str) -> TextMatches {
        let mut found = TextMatches::default();
        let mut var_slots: HashMap<usize, usize> = HashMap::new();
        let bytes = text.as_bytes();
        let mut pos = 0;
        // Running byte -> char conversion; mentions come out in order.
        let (mut counted_to, mut chars_so_far) = (0usize, 0usize);

        while pos < bytes.len() {
            if bytes[pos].is_ascii_digit() {
                // `3000rpm`, `0x1F`, `2f`: a number, not a name. Skip the
                // whole run so its tail is not read as an identifier.
                while pos < bytes.len() && is_ident_char(bytes[pos]) {
                    pos += 1;
                }
                continue;
            }
            if !is_ident_start(bytes[pos]) {
                pos += 1;
                continue;
            }

            let start = pos;
            let mut last_arrow_end = None;
            pos = ident_end(bytes, pos);
            loop {
                if let Some(end) = index_end(bytes, pos) {
                    pos = end;
                } else if bytes.get(pos) == Some(&b'.')
                    && let Some(end) = index_end(bytes, pos + 1)
                {
                    pos = end;
                } else if bytes.get(pos) == Some(&b'.')
                    && bytes.get(pos + 1).is_some_and(|&b| is_ident_start(b))
                {
                    pos = ident_end(bytes, pos + 1);
                } else if bytes[pos..].starts_with(b"->")
                    && bytes.get(pos + 2).is_some_and(|&b| is_ident_start(b))
                {
                    last_arrow_end = Some(pos + 2);
                    pos = ident_end(bytes, pos + 2);
                } else {
                    break;
                }
            }

            // The whole path first; for `p->x.y` fall back to `x.y`.
            let mut hit = None;
            let mut ambiguous = false;
            for from in std::iter::once(start).chain(last_arrow_end) {
                match self.resolve(&canonical(&text[from..pos])) {
                    Resolved::Hit(target) => {
                        hit = Some((from, target));
                        break;
                    }
                    Resolved::Ambiguous => ambiguous = true,
                    Resolved::Unknown => {}
                }
            }
            let Some((from, target)) = hit else {
                let name = &text[last_arrow_end.unwrap_or(start)..pos];
                if ambiguous && !found.ambiguous.iter().any(|n| n == name) {
                    found.ambiguous.push(name.to_owned());
                }
                continue;
            };

            let leaves: &[usize] = match &target {
                Target::Leaf(leaf) => std::slice::from_ref(leaf),
                Target::Group(group) => &self.groups[*group],
            };
            let confident = pos - from > 1;
            let vars = leaves
                .iter()
                .map(|&leaf| {
                    let slot = *var_slots.entry(leaf).or_insert_with(|| {
                        found.vars.push(MatchedVar {
                            name: self.names[leaf].clone(),
                            confident: false,
                        });
                        found.vars.len() - 1
                    });
                    found.vars[slot].confident |= confident;
                    slot
                })
                .collect();

            chars_so_far += text[counted_to..from].chars().count();
            let chars_start = chars_so_far;
            // Names are ASCII, so bytes and chars advance together inside one.
            chars_so_far += pos - from;
            counted_to = pos;
            found.mentions.push(Mention {
                bytes: from..pos,
                chars: chars_start..chars_so_far,
                vars,
            });
        }
        found
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn ident_end(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && is_ident_char(bytes[pos]) {
        pos += 1;
    }
    pos
}

/// End of a `[123]` index starting at `pos`, if there is one.
fn index_end(bytes: &[u8], pos: usize) -> Option<usize> {
    if bytes.get(pos) != Some(&b'[') {
        return None;
    }
    let mut end = pos + 1;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    (end > pos + 1 && bytes.get(end) == Some(&b']')).then_some(end + 1)
}

/// One spelling per name: `buf.[3]` is read as the catalog's `buf[3]`, and a
/// pointer member access reads `p->x`.
fn canonical(name: &str) -> String {
    name.replace("->", ".").replace(".[", "[")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variable::test_support::param;

    fn index(names: &[&str]) -> NameIndex {
        let vars: Vec<VarDescriptor> = names.iter().map(|name| param(*name)).collect();
        NameIndex::new(&vars)
    }

    fn names(found: &TextMatches) -> Vec<&str> {
        found.vars.iter().map(|v| v.name.as_str()).collect()
    }

    fn mentioned<'a>(text: &'a str, found: &TextMatches) -> Vec<&'a str> {
        found
            .mentions
            .iter()
            .map(|m| &text[m.bytes.clone()])
            .collect()
    }

    const PROJECT: &[&str] = &[
        "rotor_position_abz",
        "refCurrent_uvw.u",
        "refCurrent_uvw.v",
        "refCurrent_uvw.w",
        "fedCurrent_uvw.u",
        "fedCurrent_uvw.v",
        "fedCurrent_uvw.w",
        "outVoltage_uvw.u",
        "outVoltage_uvw.v",
        "outVoltage_uvw.w",
        "appliedVoltage_uvw.u",
        "appliedVoltage_uvw.v",
        "appliedVoltage_uvw.w",
        "satActive",
        "satExcessU",
        "satExcessV",
        "satExcessW",
        "switchDuty.dutyU",
        "switchDuty.dutyV",
        "switchDuty.dutyW",
        "dutyLimitCmd",
        "thetaAdvCounts",
        "speed_rpm",
    ];

    /// The checklist from the feature request, verbatim.
    const CHECKLIST: &str = "主 WAVE 保留原 12 列。若能一次同时采齐，另导出以下诊断列。通道不足时保持同一工况再录一段，采样设置同上，文件名在主文件名末尾加 _diag.csv（替换原扩展名）。分两次录的波形不能按行对齐。以下顺序可独立配置一组 11 通道。

通道\tPE-ViewX 变量名\t单位及用途
1–3\trotor_position_abz、refCurrent_uvw.u、fedCurrent_uvw.u\t电角度计数、U 相参考与反馈（A），定位跟踪误差
4–5\toutVoltage_uvw.u、appliedVoltage_uvw.u\tV，限幅前指令及扣除未实现部分后的电压估算，两者均为控制器内部量
6\tsatActive\t0/1，任一相发生软件限幅即为 1
7–9\tsatExcessU、satExcessV、satExcessW\tV，三相各自未实现的电压，保留正负号
10\tswitchDuty.dutyU\tU 相归一化调制指令，和 dutyLimitCmd 比较
11\tthetaAdvCounts\t电角度前推计数，核对高速补偿";

    #[test]
    fn checklist_yields_its_channels_in_order() {
        let found = index(PROJECT).find(CHECKLIST);
        assert_eq!(
            names(&found),
            [
                "rotor_position_abz",
                "refCurrent_uvw.u",
                "fedCurrent_uvw.u",
                "outVoltage_uvw.u",
                "appliedVoltage_uvw.u",
                "satActive",
                "satExcessU",
                "satExcessV",
                "satExcessW",
                "switchDuty.dutyU",
                // Mentioned only for comparison; the operator deselects it.
                "dutyLimitCmd",
                "thetaAdvCounts",
            ]
        );
        assert!(found.vars.iter().all(|v| v.confident));
        assert!(found.ambiguous.is_empty());
        // Each mention covers exactly the name, in bytes and in chars.
        for m in &found.mentions {
            let by_chars: String = CHECKLIST
                .chars()
                .skip(m.chars.start)
                .take(m.chars.len())
                .collect();
            assert_eq!(by_chars, &CHECKLIST[m.bytes.clone()]);
            assert_eq!(by_chars, found.vars[m.vars[0]].name);
        }
    }

    #[test]
    fn names_are_whole_identifiers_and_case_sensitive() {
        let found = index(PROJECT).find("satActive2 xsatActive SATACTIVE satactive _satActive");
        assert!(found.vars.is_empty(), "{:?}", names(&found));

        let text = "(satActive),`satActive`=1；变量satActive的值";
        let found = index(PROJECT).find(text);
        assert_eq!(names(&found), ["satActive"]);
        assert_eq!(found.mentions.len(), 3);
    }

    #[test]
    fn struct_name_stands_for_all_members() {
        let text = "记录 refCurrent_uvw 和 switchDuty";
        let found = index(PROJECT).find(text);
        assert_eq!(
            names(&found),
            [
                "refCurrent_uvw.u",
                "refCurrent_uvw.v",
                "refCurrent_uvw.w",
                "switchDuty.dutyU",
                "switchDuty.dutyV",
                "switchDuty.dutyW",
            ]
        );
        assert_eq!(mentioned(text, &found), ["refCurrent_uvw", "switchDuty"]);
        assert_eq!(found.mentions[0].vars, [0, 1, 2]);
    }

    #[test]
    fn trailing_part_matches_only_when_unique() {
        let found = index(PROJECT).find("dutyU and dutyV");
        assert_eq!(names(&found), ["switchDuty.dutyU", "switchDuty.dutyV"]);

        // `u` ends four different names.
        let found = index(PROJECT).find("phase u current");
        assert!(found.vars.is_empty());
        assert_eq!(found.ambiguous, ["u"]);
    }

    #[test]
    fn exact_name_beats_a_trailing_part() {
        let found = index(&["speed", "motor.speed"]).find("speed");
        assert_eq!(names(&found), ["speed"]);
    }

    #[test]
    fn unknown_qualifier_is_not_guessed_away() {
        // The text names motor2; motor1.speed must not be offered instead.
        let found = index(&["motor1.speed"]).find("motor2.speed");
        assert!(found.vars.is_empty());
    }

    #[test]
    fn file_names_do_not_match_the_struct_they_are_named_after() {
        let found = index(&["motor.speed", "motor.torque", "wave"]).find("see motor.h, wave.csv");
        assert!(found.vars.is_empty(), "{:?}", names(&found));
    }

    #[test]
    fn pointer_access_is_read_as_member_access() {
        let project = index(&["motor.speed", "ctrl.pid.kp"]);
        assert_eq!(names(&project.find("motor->speed")), ["motor.speed"]);

        // `self` is not a global: only the member path can identify it.
        let text = "self->pid.kp";
        let found = project.find(text);
        assert_eq!(names(&found), ["ctrl.pid.kp"]);
        assert_eq!(mentioned(text, &found), ["pid.kp"]);
    }

    #[test]
    fn array_elements_match_either_spelling() {
        let project = index(&["adc[0]", "adc[1]", "bank[0].gain", "bank[1].gain"]);
        assert_eq!(names(&project.find("adc[1]")), ["adc[1]"]);
        assert_eq!(names(&project.find("adc.[0]")), ["adc[0]"]);
        assert_eq!(names(&project.find("bank[1].gain")), ["bank[1].gain"]);
        assert_eq!(names(&project.find("bank[1]")), ["bank[1].gain"]);
        assert_eq!(names(&project.find("adc")), ["adc[0]", "adc[1]"]);
        // A symbolic index names the array, not one element.
        assert_eq!(names(&project.find("adc[i]")), ["adc[0]", "adc[1]"]);
    }

    #[test]
    fn numbers_and_units_are_not_names() {
        let found = index(&["rpm", "f", "x1F"]).find("3000rpm 2f 0x1F 1.5e3");
        assert!(found.vars.is_empty(), "{:?}", names(&found));
    }

    #[test]
    fn single_letter_names_start_out_excluded() {
        let found = index(&["U", "V", "id"]).find("U 相（V），id");
        assert_eq!(
            found
                .vars
                .iter()
                .map(|v| (v.name.as_str(), v.confident))
                .collect::<Vec<_>>(),
            [("U", false), ("V", false), ("id", true)]
        );
    }

    #[test]
    fn variable_keeps_its_name_over_a_struct_spelled_the_same() {
        // Flat legacy definitions can list both; order must not matter.
        for project in [&["gain", "gain.kp"], &["gain.kp", "gain"]] {
            let found = index(project).find("gain");
            assert_eq!(names(&found), ["gain"], "{project:?}");
        }
    }

    #[test]
    fn repeated_mentions_share_one_variable() {
        let found = index(PROJECT).find("satActive, satActive; satActive");
        assert_eq!(names(&found), ["satActive"]);
        assert_eq!(found.mentions.len(), 3);
        assert!(found.mentions.iter().all(|m| m.vars == [0]));
    }
}
