use std::collections::BTreeMap;

use assemblrr_core::setup::validator::field_is_active;
use assemblrr_protocol::{
    FieldType, FieldValidationError, FieldVisibility, SetupAnswers, SetupField,
    SetupSchemaResponse, SetupStep,
};
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerKind {
    Select,
    MultiSelect,
    DiskPicker,
}

/// Reusable schema-driven form state shared by the First-Run Setup Wizard and Settings editor.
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
    pub editing_text: bool,
    pub text_buf: String,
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
            editing_text: false,
            text_buf: String::new(),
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

    pub fn is_field_readonly(&self, field: &SetupField) -> bool {
        self.settings_mode && self.schema.installed && field.id == "install_dir"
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
        match field.field_type {
            FieldType::Toggle => {
                let cur = self.answers.get_bool(&field.id).unwrap_or(false);
                self.answers.values.insert(field.id.clone(), json!(!cur));
                self.clamp_field_idx();
            }
            FieldType::Text | FieldType::Password | FieldType::Path => {
                self.text_buf = self
                    .answers
                    .get_str(&field.id)
                    .unwrap_or("")
                    .to_string();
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
            let val = self.text_buf.trim().to_string();
            if field.secret && val.is_empty() {
                self.answers.values.remove(&field.id);
            } else {
                self.answers.values.insert(field.id.clone(), json!(val));
            }
            self.field_errors.remove(&field.id);
        }
        self.editing_text = false;
        self.text_buf.clear();
    }

    pub fn cancel_text_edit(&mut self) {
        self.editing_text = false;
        self.text_buf.clear();
    }

    pub fn cycle_select_inline(&mut self, delta: isize) {
        let Some(field) = self.selected_field().cloned() else {
            return;
        };
        if field.field_type == FieldType::Toggle {
            let cur = self.answers.get_bool(&field.id).unwrap_or(false);
            self.answers.values.insert(field.id.clone(), json!(!cur));
            self.clamp_field_idx();
            return;
        }
        if field.field_type != FieldType::Select || field.options.is_empty() {
            return;
        }
        let cur = self.answers.get_str(&field.id).unwrap_or("");
        let idx = field
            .options
            .iter()
            .position(|o| o.value == cur)
            .unwrap_or(0);
        let next = (idx as isize + delta).rem_euclid(field.options.len() as isize) as usize;
        self.answers
            .values
            .insert(field.id.clone(), json!(field.options[next].value));
        self.field_errors.remove(&field.id);
        self.clamp_field_idx();
    }

    pub fn open_disk_picker(&mut self) -> bool {
        if self.schema.preflight.disks.is_empty() {
            return false;
        }
        if self.current_step().is_some_and(|s| s.id == "storage") {
            self.picker = Some((PickerKind::DiskPicker, 0));
            return true;
        }
        false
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

    fn cli_schema() -> SetupSchemaResponse {
        build_setup_schema(
            PreflightReport {
                docker_available: true,
                docker_compose_available: true,
                detected_gpu: "amd".into(),
                disks: vec![],
                timezone: "UTC".into(),
                default_install_dir: "/home/u/naelu".into(),
                default_media_dir: "/home/u/naelu-media".into(),
            },
            None,
            true,
        )
    }

    #[test]
    fn cli_wizard_defaults_seerr_enabled_and_hides_vpn_fields_when_toggled_off() {
        let mut form = SchemaForm::from_schema(cli_schema(), false, None);
        assert_eq!(form.answers.get_bool("seerr_enabled"), Some(true));

        let vpn_idx = form
            .schema
            .steps
            .iter()
            .position(|s| s.id == "vpn")
            .unwrap();
        form.select_step(vpn_idx);
        let on_count = form.visible_fields().len();
        assert!(on_count > 1);

        // Toggle vpn_enabled off
        form.start_edit_selected();
        assert_eq!(form.answers.get_bool("vpn_enabled"), Some(false));
        assert_eq!(form.visible_fields().len(), 1);
    }

    #[test]
    fn settings_mode_tracks_dirty_and_discards_cleanly() {
        let mut form = SchemaForm::from_schema(cli_schema(), true, None);
        assert!(!form.is_dirty());
        let quality_idx = form
            .schema
            .steps
            .iter()
            .position(|s| s.id == "quality")
            .unwrap();
        form.select_step(quality_idx);
        form.cycle_select_inline(1);
        assert!(form.is_dirty());
        form.discard();
        assert!(!form.is_dirty());
    }
}
