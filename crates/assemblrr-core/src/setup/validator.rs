use assemblrr_protocol::{
    FieldType, FieldValidationError, SetupAnswers, SetupField, SetupSchemaResponse,
};

/// Evaluates whether a field's `when` conditions match the current answer map.
pub fn field_is_active(field: &SetupField, answers: &SetupAnswers) -> bool {
    for (dep_id, expected) in &field.when {
        match answers.values.get(dep_id) {
            Some(actual) if actual == expected => {}
            _ => return false,
        }
    }
    true
}

/// Validates setup answers against the canonical schema (or a single step if `only_step` is set).
pub fn validate_answers(
    schema: &SetupSchemaResponse,
    answers: &SetupAnswers,
    only_step: Option<&str>,
) -> Vec<FieldValidationError> {
    let mut errors = Vec::new();
    // A blank secret refers to a file under the current stack directory.
    // Never implicitly copy credentials to a different directory.
    let moving_stack = answers.get_str("install_dir").is_some_and(|target| {
        schema
            .steps
            .iter()
            .flat_map(|step| &step.fields)
            .find(|f| f.id == "install_dir")
            .and_then(|f| f.default_value.as_ref()?.as_str())
            .is_some_and(|current| std::path::Path::new(current) != std::path::Path::new(target))
    });

    for step in &schema.steps {
        if let Some(target) = only_step {
            if step.id != target {
                continue;
            }
        }
        for field in &step.fields {
            if !field_is_active(field, answers) {
                continue;
            }
            let val = answers.values.get(&field.id);
            if field.secret
                && !field.required
                && moving_stack
                && answers
                    .get_str(&field.id)
                    .is_none_or(|s| s.trim().is_empty())
                && (!matches!(field.id.as_str(), "usenet_user" | "usenet_password")
                    || answers
                        .get_str("usenet_host")
                        .is_some_and(|h| !h.trim().is_empty()))
            {
                errors.push(FieldValidationError {
                    field_id: field.id.clone(),
                    message: format!("Enter {} again for the new stack directory.", field.label),
                });
                continue;
            }
            if field.required {
                let missing = match val {
                    None | Some(serde_json::Value::Null) => true,
                    Some(serde_json::Value::String(s)) => s.trim().is_empty(),
                    Some(serde_json::Value::Array(a)) => a.is_empty(),
                    _ => false,
                };
                if missing {
                    errors.push(FieldValidationError {
                        field_id: field.id.clone(),
                        message: format!("{} is required", field.label),
                    });
                    continue;
                }
            }

            if let Some(v) = val {
                match field.field_type {
                    FieldType::Select => {
                        if let Some(s) = v.as_str() {
                            if !s.is_empty()
                                && !field.options.is_empty()
                                && !field.options.iter().any(|o| o.value == s)
                            {
                                errors.push(FieldValidationError {
                                    field_id: field.id.clone(),
                                    message: format!("Invalid option '{}' for {}", s, field.label),
                                });
                            }
                        }
                    }
                    FieldType::Path => {
                        if let Some(s) = v.as_str() {
                            let trimmed = s.trim();
                            if !trimmed.is_empty()
                                && (trimmed.contains('\n') || trimmed.contains(".."))
                            {
                                errors.push(FieldValidationError {
                                    field_id: field.id.clone(),
                                    message: format!(
                                        "{} must be a clean absolute path without '..'",
                                        field.label
                                    ),
                                });
                            }
                        }
                    }
                    FieldType::Text | FieldType::Password => {
                        if field.id == "auth_username" {
                            if let Some(s) = v.as_str() {
                                if s.contains(char::is_whitespace) {
                                    errors.push(FieldValidationError {
                                        field_id: field.id.clone(),
                                        message: "Username must not contain spaces".to_string(),
                                    });
                                }
                            }
                        } else if matches!(field.id.as_str(), "usenet_port" | "usenet_connections")
                        {
                            if let Some(s) = v.as_str() {
                                let trimmed = s.trim();
                                if !trimmed.is_empty()
                                    && trimmed.parse::<u16>().ok().filter(|&n| n > 0).is_none()
                                {
                                    errors.push(FieldValidationError {
                                        field_id: field.id.clone(),
                                        message: format!(
                                            "{} must be a number between 1 and 65535",
                                            field.label
                                        ),
                                    });
                                }
                            }
                        }
                    }
                    FieldType::MultiSelect => {
                        if let Some(arr) = v.as_array() {
                            if !field.options.is_empty() {
                                for item in arr {
                                    if let Some(s) = item.as_str() {
                                        if !field.options.iter().any(|o| o.value == s) {
                                            errors.push(FieldValidationError {
                                                field_id: field.id.clone(),
                                                message: format!(
                                                    "Invalid option '{}' for {}",
                                                    s, field.label
                                                ),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                    FieldType::Toggle => {}
                }
            }
        }
    }

    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::schema::build_setup_schema;
    use assemblrr_protocol::PreflightReport;
    use serde_json::json;

    fn test_schema() -> SetupSchemaResponse {
        build_setup_schema(
            PreflightReport {
                docker_available: true,
                docker_compose_available: true,
                detected_gpu: "amd".to_string(),
                disks: vec![],
                timezone: "UTC".to_string(),
                default_install_dir: "/home/u/assemblrr".to_string(),
                default_media_dir: "/home/u/assemblrr-media".to_string(),
            },
            None,
            false,
        )
    }

    #[test]
    fn installed_stack_still_requires_missing_credentials_for_the_active_protocol() {
        let dir = tempfile::tempdir().unwrap();
        let mut answers = SetupAnswers::default();
        answers.values.insert("vpn_enabled".into(), json!(true));
        answers
            .values
            .insert("vpn_provider".into(), json!("protonvpn"));
        answers.values.insert("vpn_type".into(), json!("openvpn"));
        let mut cfg = crate::setup::apply::config_from_answers(&answers, None).unwrap();
        cfg.paths.install_dir = dir.path().to_owned();
        std::fs::create_dir_all(cfg.secrets_dir()).unwrap();
        std::fs::write(cfg.secrets_dir().join("openvpn_user.txt"), " ").unwrap();
        let schema = build_setup_schema(test_schema().preflight, Some(&cfg), false);
        assert!(schema.installed);
        let missing = |answers: &SetupAnswers| {
            validate_answers(&schema, answers, Some("vpn"))
                .into_iter()
                .map(|err| err.field_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(missing(&answers), ["openvpn_user", "openvpn_password"]);
        answers.values.insert("vpn_type".into(), json!("wireguard"));
        answers
            .values
            .insert("wireguard_addresses".into(), json!("10.0.0.2/32"));
        assert_eq!(missing(&answers), ["wireguard_private_key"]);
    }

    #[test]
    fn changing_stack_directory_requires_credentials_for_active_fields() {
        let dir = tempfile::tempdir().unwrap();
        let mut answers = SetupAnswers::default();
        answers.values.insert("vpn_enabled".into(), json!(true));
        answers.values.insert("vpn_type".into(), json!("openvpn"));
        let mut cfg = crate::setup::apply::config_from_answers(&answers, None).unwrap();
        cfg.paths.install_dir = dir.path().to_owned();
        std::fs::create_dir_all(cfg.secrets_dir()).unwrap();
        for name in ["auth_password", "openvpn_user", "openvpn_password"] {
            std::fs::write(cfg.secrets_dir().join(format!("{name}.txt")), "saved").unwrap();
        }
        let schema = build_setup_schema(test_schema().preflight, Some(&cfg), false);
        for field in schema.steps.iter().flat_map(|s| &s.fields) {
            if let Some(value) = &field.default_value {
                answers.values.insert(field.id.clone(), value.clone());
            }
        }
        assert!(validate_answers(&schema, &answers, None).is_empty());
        answers
            .values
            .insert("install_dir".into(), json!(dir.path().join("new")));
        let errors = validate_answers(&schema, &answers, None);
        assert_eq!(
            errors
                .iter()
                .map(|e| e.field_id.as_str())
                .collect::<Vec<_>>(),
            ["auth_password", "openvpn_user", "openvpn_password"]
        );
        answers.values.insert("vpn_enabled".into(), json!(false));
        answers
            .values
            .insert("auth_password".into(), json!("new-password"));
        assert!(validate_answers(&schema, &answers, None).is_empty());
    }

    #[test]
    fn skips_vpn_fields_when_disabled() {
        let schema = test_schema();
        let mut answers = SetupAnswers::default();
        answers.values.insert("auth_username".into(), json!("alex"));
        answers
            .values
            .insert("auth_password".into(), json!("s3cr3t"));
        answers.values.insert("timezone".into(), json!("UTC"));
        answers
            .values
            .insert("media_dir".into(), json!("/data/media"));
        answers
            .values
            .insert("install_dir".into(), json!("/home/alex/assemblrr"));
        answers.values.insert("quality_tier".into(), json!("4k"));
        answers
            .values
            .insert("quality_source".into(), json!("bluray"));
        answers
            .values
            .insert("gpu_transcoding".into(), json!("amd"));
        answers
            .values
            .insert("subtitle_languages".into(), json!(["en", "el"]));
        answers.values.insert("vpn_enabled".into(), json!(false));

        let errs = validate_answers(&schema, &answers, None);
        assert!(errs.is_empty(), "expected no errors, got: {errs:?}");
    }

    #[test]
    fn requires_at_least_one_subtitle_language() {
        let schema = test_schema();
        let mut answers = SetupAnswers::default();
        answers.values.insert("subtitle_languages".into(), json!([]));

        let errs = validate_answers(&schema, &answers, Some("subtitles"));
        let ids: Vec<&str> = errs.iter().map(|e| e.field_id.as_str()).collect();
        assert!(ids.contains(&"subtitle_languages"));
    }

    #[test]
    fn enforces_wireguard_fields_when_vpn_enabled() {
        let schema = test_schema();
        let mut answers = SetupAnswers::default();
        answers.values.insert("vpn_enabled".into(), json!(true));
        answers
            .values
            .insert("vpn_provider".into(), json!("protonvpn"));
        answers.values.insert("vpn_type".into(), json!("wireguard"));

        let errs = validate_answers(&schema, &answers, Some("vpn"));
        let ids: Vec<&str> = errs.iter().map(|e| e.field_id.as_str()).collect();
        assert!(ids.contains(&"wireguard_private_key"));
        assert!(ids.contains(&"wireguard_addresses"));
        assert!(!ids.contains(&"openvpn_user"));
    }

    #[test]
    fn rejects_invalid_select_and_traversal_paths() {
        let schema = test_schema();
        let mut answers = SetupAnswers::default();
        answers.values.insert("quality_tier".into(), json!("8k_fake"));
        answers
            .values
            .insert("quality_source".into(), json!("bluray"));
        answers
            .values
            .insert("gpu_transcoding".into(), json!("amd"));
        answers
            .values
            .insert("media_dir".into(), json!("/home/../etc"));
        answers
            .values
            .insert("install_dir".into(), json!("/home/u/assemblrr"));

        let q_errs = validate_answers(&schema, &answers, Some("quality"));
        assert_eq!(q_errs.len(), 1);
        assert_eq!(q_errs[0].field_id, "quality_tier");

        let s_errs = validate_answers(&schema, &answers, Some("storage"));
        assert_eq!(s_errs.len(), 1);
        assert_eq!(s_errs[0].field_id, "media_dir");
    }
}
