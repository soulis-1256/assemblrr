use std::collections::BTreeMap;

use assemblrr_core::setup::validator::field_is_active;
use assemblrr_protocol::{
    FieldType, FieldValidationError, FieldVisibility, SetupAnswers, SetupField,
    SetupSchemaResponse, SetupStep,
};
use serde_json::json;

/// Simple single-line text input with full cursor movement.
#[derive(Debug, Clone, Default)]
pub struct TextInput {
    pub value: String,
    /// Character index (0..=chars().count()).
    pub cursor: usize,
}

impl TextInput {
    pub fn set(&mut self, text: impl Into<String>) {
        self.value = text.into();
        self.cursor = self.value.chars().count();
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    fn byte_index(&self, char_idx: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.value.len())
    }

    pub fn insert_char(&mut self, c: char) {
        let idx = self.byte_index(self.cursor);
        self.value.insert(idx, c);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.byte_index(self.cursor - 1);
        let end = self.byte_index(self.cursor);
        self.value.replace_range(start..end, "");
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        let len = self.value.chars().count();
        if self.cursor >= len {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.value.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let len = self.value.chars().count();
        if self.cursor < len {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.value.chars().count();
    }

    pub fn clear_to_start(&mut self) {
        let end = self.byte_index(self.cursor);
        self.value.replace_range(0..end, "");
        self.cursor = 0;
    }

    pub fn delete_word_back(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let chars: Vec<char> = self.value.chars().collect();
        let mut pos = self.cursor;
        while pos > 0 && chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        while pos > 0 && !chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        let start = self.byte_index(pos);
        let end = self.byte_index(self.cursor);
        self.value.replace_range(start..end, "");
        self.cursor = pos;
    }

    /// Renders the value with an inline vertical bar cursor at the active position.
    pub fn render_with_cursor(&self, masked: bool) -> String {
        let chars: Vec<char> = self.value.chars().collect();
        let pos = self.cursor.min(chars.len());
        if masked {
            let left = "•".repeat(pos);
            let right = "•".repeat(chars.len() - pos);
            format!("{left}▏{right}")
        } else {
            let left: String = chars[..pos].iter().collect();
            let right: String = chars[pos..].iter().collect();
            format!("{left}▏{right}")
        }
    }

    /// Renders with an inline cursor, horizontally windowing around the cursor
    /// when the text exceeds `max_width` so the cursor is always visible.
    pub fn render_with_cursor_window(&self, masked: bool, max_width: usize) -> String {
        let full = self.render_with_cursor(masked);
        let chars: Vec<char> = full.chars().collect();
        if max_width == 0 || chars.len() <= max_width {
            return full;
        }
        let cursor_idx = self.cursor.min(chars.len().saturating_sub(1));
        if max_width <= 3 {
            let start = cursor_idx.saturating_sub(max_width.saturating_sub(1));
            return chars[start..(start + max_width).min(chars.len())]
                .iter()
                .collect();
        }
        let half = max_width / 2;
        let mut start = cursor_idx.saturating_sub(half);
        if start + max_width > chars.len() {
            start = chars.len().saturating_sub(max_width);
        }
        let end = (start + max_width).min(chars.len());
        let mut slice: Vec<char> = chars[start..end].to_vec();
        if start > 0 && !slice.is_empty() {
            slice[0] = '…';
        }
        if end < chars.len() && !slice.is_empty() {
            let last = slice.len() - 1;
            slice[last] = '…';
        }
        slice.into_iter().collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerKind {
    Select,
    MultiSelect,
    DiskPicker,
}

/// Reusable schema-driven form state shared by the Setup Wizard and Settings editor.
#[derive(Debug, Clone)]
pub struct SchemaForm {
    pub schema: SetupSchemaResponse,
    pub answers: SetupAnswers,
    pub initial_answers: SetupAnswers,
    pub step_idx: usize,
    pub field_idx: usize,
    pub show_advanced: bool,
    pub settings_mode: bool,
    pub review_step: bool,
    pub review_selected: usize,
    pub editing_text: bool,
    pub text_input: TextInput,
    pub reveal_secret: bool,
    pub picker: Option<(PickerKind, usize)>,
    pub field_errors: BTreeMap<String, String>,
    pub banner: Option<(String, bool)>,
    pub replace_id: Option<String>,
}

impl SchemaForm {
    pub fn from_schema(
        schema: SetupSchemaResponse,
        settings_mode: bool,
        replace_id: Option<String>,
    ) -> Self {
        let mut answers = SetupAnswers::default();
        for step in &schema.steps {
            for field in &step.fields {
                if let Some(val) = &field.default_value {
                    answers.values.insert(field.id.clone(), val.clone());
                } else if field.field_type == FieldType::Toggle {
                    answers.values.insert(field.id.clone(), json!(false));
                } else if field.field_type == FieldType::MultiSelect {
                    answers.values.insert(field.id.clone(), json!([]));
                }
            }
        }
        let initial_answers = answers.clone();
        Self {
            schema,
            answers,
            initial_answers,
            step_idx: 0,
            field_idx: 0,
            show_advanced: settings_mode,
            settings_mode,
            review_step: false,
            review_selected: 0,
            editing_text: false,
            text_input: TextInput::default(),
            reveal_secret: false,
            picker: None,
            field_errors: BTreeMap::new(),
            banner: None,
            replace_id,
        }
    }

    pub fn current_step(&self) -> Option<&SetupStep> {
        self.schema.steps.get(self.step_idx)
    }

    pub fn visible_fields(&self) -> Vec<&SetupField> {
        let Some(step) = self.current_step() else {
            return Vec::new();
        };
        step.fields
            .iter()
            .filter(|f| {
                field_is_active(f, &self.answers)
                    && (self.show_advanced
                        || self.settings_mode
                        || f.visibility == FieldVisibility::Express)
            })
            .collect()
    }

    pub fn selected_field(&self) -> Option<&SetupField> {
        let fields = self.visible_fields();
        fields.get(self.field_idx).copied()
    }

    pub fn clamp_field_idx(&mut self) {
        let len = self.visible_fields().len();
        if len == 0 {
            self.field_idx = 0;
        } else if self.field_idx >= len {
            self.field_idx = len - 1;
        }
    }

    pub fn select_step(&mut self, idx: usize) {
        if idx < self.schema.steps.len() {
            self.step_idx = idx;
            self.review_step = false;
            self.field_idx = 0;
            self.editing_text = false;
            self.picker = None;
            self.banner = None;
            self.clamp_field_idx();
        }
    }

    pub fn move_field(&mut self, delta: isize) {
        let len = self.visible_fields().len();
        if len == 0 {
            return;
        }
        let next = (self.field_idx as isize + delta).rem_euclid(len as isize) as usize;
        self.field_idx = next;
    }

    pub fn move_review(&mut self, delta: isize) {
        let len = self.summary_rows().len();
        if len == 0 {
            self.review_selected = 0;
            return;
        }
        self.review_selected =
            (self.review_selected as isize + delta).rem_euclid(len as isize) as usize;
    }

    /// Lock the stack config directory once installed—both in Settings and when
    /// re-running the Setup Wizard—so users cannot accidentally orphan secrets/configs.
    pub fn is_field_readonly(&self, field: &SetupField) -> bool {
        self.schema.installed && field.id == "install_dir"
    }

    pub fn is_dirty(&self) -> bool {
        self.answers != self.initial_answers
    }

    pub fn step_dirty(&self, step: &SetupStep) -> bool {
        step.fields.iter().any(|f| {
            self.answers.values.get(&f.id) != self.initial_answers.values.get(&f.id)
        })
    }

    pub fn discard(&mut self) {
        self.answers = self.initial_answers.clone();
        self.editing_text = false;
        self.text_input.clear();
        self.picker = None;
        self.field_errors.clear();
        self.banner = None;
        self.clamp_field_idx();
    }

    pub fn set_field_errors(&mut self, errors: Vec<FieldValidationError>) {
        self.field_errors.clear();
        for err in errors {
            self.field_errors.insert(err.field_id, err.message);
        }
    }

    pub fn display_value(&self, field: &SetupField) -> String {
        match field.field_type {
            FieldType::Toggle => {
                if self.answers.get_bool(&field.id).unwrap_or(false) {
                    "[x] Enabled".to_string()
                } else {
                    "[ ] Disabled".to_string()
                }
            }
            FieldType::Password => {
                let raw = self.answers.get_str(&field.id).unwrap_or("");
                if raw.is_empty() {
                    if !field.required && self.schema.installed {
                        "(saved — leave blank to keep)".to_string()
                    } else if !field.required {
                        "(optional)".to_string()
                    } else {
                        "(required)".to_string()
                    }
                } else if self.reveal_secret {
                    raw.to_string()
                } else {
                    "•".repeat(raw.chars().count().min(24))
                }
            }
            FieldType::Text | FieldType::Path => {
                let raw = self.answers.get_str(&field.id).unwrap_or("");
                if raw.is_empty() {
                    field
                        .placeholder
                        .clone()
                        .unwrap_or_else(|| "(empty)".to_string())
                } else {
                    raw.to_string()
                }
            }
            FieldType::Select => {
                let cur = self.answers.get_str(&field.id).unwrap_or("");
                field
                    .options
                    .iter()
                    .find(|o| o.value == cur)
                    .map(|o| o.label.clone())
                    .unwrap_or_else(|| cur.to_string())
            }
            FieldType::MultiSelect => {
                let selected = self.answers.get_str_list(&field.id).unwrap_or_default();
                if selected.is_empty() {
                    "(none selected)".to_string()
                } else {
                    selected
                        .iter()
                        .map(|val| {
                            field
                                .options
                                .iter()
                                .find(|o| o.value == *val)
                                .map(|o| o.label.as_str())
                                .unwrap_or(val.as_str())
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            }
        }
    }

    pub fn start_edit_selected(&mut self) {
        let Some(field) = self.selected_field().cloned() else {
            return;
        };
        if self.is_field_readonly(&field) {
            self.banner = Some((
                "Stack Config Directory is locked after installation.".to_string(),
                false,
            ));
            return;
        }
        self.field_errors.remove(&field.id);
        self.banner = None;
        match field.field_type {
            FieldType::Toggle => {
                let cur = self.answers.get_bool(&field.id).unwrap_or(false);
                self.answers.values.insert(field.id.clone(), json!(!cur));
                self.clamp_field_idx();
            }
            FieldType::Text | FieldType::Password | FieldType::Path => {
                let existing = self.answers.get_str(&field.id).unwrap_or("").to_string();
                self.text_input.set(existing);
                self.editing_text = true;
            }
            FieldType::Select => {
                let cur = self.answers.get_str(&field.id).unwrap_or("");
                let idx = field
                    .options
                    .iter()
                    .position(|o| o.value == cur)
                    .unwrap_or(0);
                self.picker = Some((PickerKind::Select, idx));
            }
            FieldType::MultiSelect => {
                self.picker = Some((PickerKind::MultiSelect, 0));
            }
        }
    }

    pub fn commit_text_edit(&mut self) {
        if !self.editing_text {
            return;
        }
        if let Some(field) = self.selected_field().cloned() {
            let val = self.text_input.value.trim().to_string();
            if field.secret && val.is_empty() {
                self.answers.values.remove(&field.id);
            } else {
                self.answers.values.insert(field.id.clone(), json!(val));
            }
            self.field_errors.remove(&field.id);
        }
        self.editing_text = false;
        self.text_input.clear();
    }

    pub fn cancel_text_edit(&mut self) {
        self.editing_text = false;
        self.text_input.clear();
    }

    pub fn can_pick_disk(&self) -> bool {
        !self.schema.preflight.disks.is_empty()
            && self.selected_field().is_some_and(|f| f.id == "media_dir")
    }

    pub fn open_disk_picker(&mut self) -> bool {
        if !self.can_pick_disk() {
            return false;
        }
        self.picker = Some((PickerKind::DiskPicker, 0));
        true
    }

    pub fn picker_move(&mut self, delta: isize) {
        let Some((kind, idx)) = self.picker.clone() else {
            return;
        };
        let len = match kind {
            PickerKind::DiskPicker => self.schema.preflight.disks.len(),
            PickerKind::Select | PickerKind::MultiSelect => self
                .selected_field()
                .map(|f| f.options.len())
                .unwrap_or(0),
        };
        if len == 0 {
            return;
        }
        let next = (idx as isize + delta).rem_euclid(len as isize) as usize;
        self.picker = Some((kind, next));
    }

    pub fn picker_toggle_or_select(&mut self) {
        let Some((kind, idx)) = self.picker.clone() else {
            return;
        };
        match kind {
            PickerKind::DiskPicker => {
                if let Some(disk) = self.schema.preflight.disks.get(idx) {
                    let base = disk.mount_point.trim_end_matches('/');
                    let path = if base.is_empty() {
                        self.schema.preflight.default_media_dir.clone()
                    } else {
                        format!("{base}/assemblrr-media")
                    };
                    self.answers
                        .values
                        .insert("media_dir".to_string(), json!(path));
                    self.field_errors.remove("media_dir");
                }
                self.picker = None;
            }
            PickerKind::Select => {
                if let Some(field) = self.selected_field().cloned() {
                    if let Some(opt) = field.options.get(idx) {
                        self.answers
                            .values
                            .insert(field.id.clone(), json!(opt.value));
                        self.field_errors.remove(&field.id);
                    }
                }
                self.picker = None;
                self.clamp_field_idx();
            }
            PickerKind::MultiSelect => {
                if let Some(field) = self.selected_field().cloned() {
                    if let Some(opt) = field.options.get(idx) {
                        let mut cur = self.answers.get_str_list(&field.id).unwrap_or_default();
                        if let Some(pos) = cur.iter().position(|v| v == &opt.value) {
                            cur.remove(pos);
                        } else {
                            cur.push(opt.value.clone());
                        }
                        self.answers.values.insert(field.id.clone(), json!(cur));
                        self.field_errors.remove(&field.id);
                    }
                }
            }
        }
    }

    /// Produces a clean `SetupAnswers` payload omitting blank untouched secret fields.
    pub fn submission_answers(&self) -> SetupAnswers {
        let mut out = SetupAnswers::default();
        for step in &self.schema.steps {
            for field in &step.fields {
                if !field_is_active(field, &self.answers) {
                    continue;
                }
                if let Some(val) = self.answers.values.get(&field.id) {
                    if field.secret {
                        if let Some(s) = val.as_str() {
                            if s.trim().is_empty() {
                                continue;
                            }
                        }
                    }
                    out.values.insert(field.id.clone(), val.clone());
                }
            }
        }
        out
    }

    /// Summarizes active answers for the Setup Wizard review step (redacting secrets).
    pub fn summary_rows(&self) -> Vec<(String, String, String)> {
        let mut rows = Vec::new();
        for step in &self.schema.steps {
            for field in &step.fields {
                if !field_is_active(field, &self.answers) {
                    continue;
                }
                let val = if field.secret {
                    if self
                        .answers
                        .get_str(&field.id)
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        "•••••••• (set)".to_string()
                    } else if self.schema.installed {
                        "(saved)".to_string()
                    } else {
                        "(empty)".to_string()
                    }
                } else {
                    self.display_value(field)
                };
                rows.push((step.title.clone(), field.label.clone(), val));
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assemblrr_core::setup::schema::build_setup_schema;
    use assemblrr_protocol::PreflightReport;

    fn sample_schema(installed: bool) -> SetupSchemaResponse {
        let mut s = build_setup_schema(
            PreflightReport {
                docker_available: true,
                docker_compose_available: true,
                detected_gpu: "amd".into(),
                disks: vec![],
                timezone: "UTC".into(),
                default_install_dir: "/home/u/assemblrr".into(),
                default_media_dir: "/home/u/assemblrr-media".into(),
            },
            None,
            false,
        );
        s.installed = installed;
        s
    }

    #[test]
    fn text_input_supports_cursor_editing() {
        let mut input = TextInput::default();
        input.set("helo world");
        input.move_home();
        input.move_right();
        input.move_right();
        input.insert_char('l');
        assert_eq!(input.value, "hello world");
        input.move_end();
        input.delete_word_back();
        assert_eq!(input.value, "hello ");
        input.backspace();
        assert_eq!(input.value, "hello");
    }

    #[test]
    fn wizard_hides_vpn_fields_when_toggled_off_and_locks_install_dir_when_installed() {
        let mut form = SchemaForm::from_schema(sample_schema(true), false, None);
        let storage_idx = form
            .schema
            .steps
            .iter()
            .position(|s| s.id == "storage")
            .unwrap();
        form.show_advanced = true;
        form.select_step(storage_idx);
        let install_field = form
            .visible_fields()
            .into_iter()
            .find(|f| f.id == "install_dir")
            .unwrap();
        assert!(form.is_field_readonly(install_field));

        let vpn_idx = form
            .schema
            .steps
            .iter()
            .position(|s| s.id == "vpn")
            .unwrap();
        form.select_step(vpn_idx);
        let on_count = form.visible_fields().len();
        assert!(on_count > 1);

        // Toggle vpn_enabled off via Space/Enter
        form.start_edit_selected();
        assert_eq!(form.answers.get_bool("vpn_enabled"), Some(false));
        assert_eq!(form.visible_fields().len(), 1);
    }

    #[test]
    fn settings_mode_tracks_dirty_and_discards_cleanly() {
        let mut form = SchemaForm::from_schema(sample_schema(true), true, None);
        assert!(!form.is_dirty());
        let quality_idx = form
            .schema
            .steps
            .iter()
            .position(|s| s.id == "quality")
            .unwrap();
        form.select_step(quality_idx);
        form.start_edit_selected();
        form.picker_move(1);
        form.picker_toggle_or_select();
        assert!(form.is_dirty());
        form.discard();
        assert!(!form.is_dirty());
    }
}
