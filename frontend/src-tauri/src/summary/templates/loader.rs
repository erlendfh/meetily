use super::defaults;
use super::types::Template;
use std::path::PathBuf;
use tracing::{debug, info, warn};
use once_cell::sync::Lazy;
use std::sync::RwLock;

// Global storage for the bundled templates directory path
static BUNDLED_TEMPLATES_DIR: Lazy<RwLock<Option<PathBuf>>> = Lazy::new(|| RwLock::new(None));

/// Set the bundled templates directory path (called once at app startup)
pub fn set_bundled_templates_dir(path: PathBuf) {
    info!("Bundled templates directory set to: {:?}", path);
    if let Ok(mut dir) = BUNDLED_TEMPLATES_DIR.write() {
        *dir = Some(path);
    }
}

/// Get the user's custom templates directory path.
///
/// Portable / self-contained build: templates live inside the program's own
/// install directory (`<exe_dir>/data/templates`) rather than under
/// `%APPDATA%` / `~/Library/Application Support`.
fn get_custom_templates_dir() -> Option<PathBuf> {
    Some(crate::paths::install_data_root().join("templates"))
}

/// Load a template from the bundled resources directory
///
/// # Arguments
/// * `template_id` - Template identifier (without .json extension)
///
/// # Returns
/// The template JSON content if found, None otherwise
fn load_bundled_template(template_id: &str) -> Option<String> {
    let bundled_dir = BUNDLED_TEMPLATES_DIR.read().ok()?.clone()?;
    let template_path = bundled_dir.join(format!("{}.json", template_id));

    debug!("Checking for bundled template at: {:?}", template_path);

    match std::fs::read_to_string(&template_path) {
        Ok(content) => {
            info!("Loaded bundled template '{}' from {:?}", template_id, template_path);
            Some(content)
        }
        Err(e) => {
            debug!("No bundled template '{}' found: {}", template_id, e);
            None
        }
    }
}

/// Load a template from the user's custom templates directory
///
/// # Arguments
/// * `template_id` - Template identifier (without .json extension)
///
/// # Returns
/// The template JSON content if found, None otherwise
fn load_custom_template(custom_dir: &std::path::Path, template_id: &str) -> Option<String> {
    let template_path = custom_dir.join(format!("{}.json", template_id));

    debug!("Checking for custom template at: {:?}", template_path);

    match std::fs::read_to_string(&template_path) {
        Ok(content) => {
            info!("Loaded custom template '{}' from {:?}", template_id, template_path);
            Some(content)
        }
        Err(e) => {
            debug!("No custom template '{}' found: {}", template_id, e);
            None
        }
    }
}

/// Load and parse a template by identifier
///
/// This function implements a fallback strategy:
/// 1. Check user's custom templates directory
/// 2. Check bundled resources directory (app templates)
/// 3. Fall back to built-in embedded templates
/// 4. Return error if not found in any location
///
/// # Arguments
/// * `template_id` - Template identifier (e.g., "daily_standup", "standard_meeting")
///
/// # Returns
/// Parsed and validated Template struct
pub fn get_template(template_id: &str) -> Result<Template, String> {
    let dir = get_custom_templates_dir()
        .ok_or_else(|| "Could not resolve custom templates directory".to_string())?;
    get_template_from(template_id, &dir)
}

fn is_safe_template_id(id: &str) -> bool {
    !id.is_empty() && !id.contains(['/', '\\', ':', '\0'])
}

fn get_template_from(template_id: &str, custom_dir: &std::path::Path) -> Result<Template, String> {
    if !is_safe_template_id(template_id) {
        return Err("Invalid template id".to_string());
    }
    info!("Loading template: {}", template_id);

    // Try custom template first, then bundled, then built-in
    let json_content = if let Some(custom_content) = load_custom_template(custom_dir, template_id) {
        debug!("Using custom template for '{}'", template_id);
        custom_content
    } else if let Some(bundled_content) = load_bundled_template(template_id) {
        debug!("Using bundled template for '{}'", template_id);
        bundled_content
    } else if let Some(builtin_content) = defaults::get_builtin_template(template_id) {
        debug!("Using built-in template for '{}'", template_id);
        builtin_content.to_string()
    } else {
        return Err(format!(
            "Template '{}' not found. Available templates: {}",
            template_id,
            list_template_ids().join(", ")
        ));
    };

    // Parse and validate
    validate_and_parse_template(&json_content)
}

/// Validate and parse template JSON
///
/// # Arguments
/// * `json_content` - Raw JSON string
///
/// # Returns
/// Parsed and validated Template struct
pub fn validate_and_parse_template(json_content: &str) -> Result<Template, String> {
    let template: Template = serde_json::from_str(json_content)
        .map_err(|e| format!("Failed to parse template JSON: {}", e))?;

    template.validate()?;

    Ok(template)
}

/// List all available template identifiers
///
/// Returns a combined list of:
/// - Built-in template IDs
/// - Bundled template IDs (from app resources)
/// - Custom template IDs (from user's data directory)
pub fn list_template_ids() -> Vec<String> {
    let mut ids: Vec<String> = defaults::list_builtin_template_ids()
        .into_iter()
        .map(|s| s.to_string())
        .collect();

    // Add bundled templates if directory is set
    if let Ok(bundled_dir_lock) = BUNDLED_TEMPLATES_DIR.read() {
        if let Some(bundled_dir) = bundled_dir_lock.as_ref() {
            if bundled_dir.exists() {
                match std::fs::read_dir(bundled_dir) {
                    Ok(entries) => {
                        for entry in entries.flatten() {
                            if let Some(filename) = entry.file_name().to_str() {
                                if filename.ends_with(".json") {
                                    let id = filename.strip_suffix(".json").unwrap().to_string();
                                    if !ids.contains(&id) {
                                        ids.push(id);
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        warn!("Failed to read bundled templates directory: {}", e);
                    }
                }
            }
        }
    }

    // Add custom templates if directory exists
    if let Some(custom_dir) = get_custom_templates_dir() {
        if custom_dir.exists() {
            match std::fs::read_dir(&custom_dir) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        if let Some(filename) = entry.file_name().to_str() {
                            if filename.ends_with(".json") {
                                let id = filename.strip_suffix(".json").unwrap().to_string();
                                if !ids.contains(&id) {
                                    ids.push(id);
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!("Failed to read custom templates directory: {}", e);
                }
            }
        }
    }

    ids.sort();
    ids
}

/// Sanitize a template id into a safe filename stem (prevents path traversal)
fn sanitize_template_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    cleaned.trim_matches('_').to_string()
}

/// Save (create or overwrite) a custom template in the user's templates directory.
///
/// Validates the JSON against the Template schema before writing.
/// Returns the sanitized template id that was written.
pub fn save_custom_template(template_id: &str, json_content: &str) -> Result<String, String> {
    let safe_id = resolve_template_id(template_id);
    if safe_id.is_empty() {
        return Err("Template id must contain at least one alphanumeric character".to_string());
    }

    let dir = get_custom_templates_dir()
        .ok_or_else(|| "Could not resolve custom templates directory".to_string())?;
    write_custom_template(&dir, &safe_id, json_content)?;
    Ok(safe_id)
}

// Preserve IDs discovered on disk, including manually installed templates.
fn resolve_template_id(id: &str) -> String {
    if is_safe_template_id(id) && list_template_ids().iter().any(|existing| existing == id) {
        return id.to_string();
    }
    sanitize_template_id(id)
}

fn write_custom_template(dir: &std::path::Path, id: &str, json_content: &str) -> Result<(), String> {
    use std::io::Write;

    validate_and_parse_template(json_content)?;
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Failed to create templates directory: {}", e))?;

    // Publish only a complete file so summary generation can read during an edit.
    let path = dir.join(format!("{}.json", id));
    let mut file = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("Failed to create temporary template: {}", e))?;
    file.write_all(json_content.as_bytes())
        .map_err(|e| format!("Failed to write template file: {}", e))?;
    file.persist(&path)
        .map_err(|e| format!("Failed to publish template file: {}", e))?;

    info!("Saved custom template '{}' to {:?}", id, path);
    Ok(())
}

/// Delete a custom template from the user's templates directory.
/// Built-in/bundled templates cannot be deleted (only user overrides).
pub fn delete_custom_template(template_id: &str) -> Result<(), String> {
    let safe_id = resolve_template_id(template_id);
    let dir = get_custom_templates_dir()
        .ok_or_else(|| "Could not resolve custom templates directory".to_string())?;
    let path = dir.join(format!("{}.json", safe_id));

    if !path.exists() {
        return Err(format!("Custom template '{}' not found", safe_id));
    }

    std::fs::remove_file(&path)
        .map_err(|e| format!("Failed to delete template file: {}", e))?;
    info!("Deleted custom template '{}'", safe_id);
    Ok(())
}

/// Returns true if the given template id has a user-defined custom override on disk.
pub fn is_custom_template(template_id: &str) -> bool {
    if !is_safe_template_id(template_id) {
        return false;
    }
    get_custom_templates_dir()
        .map(|d| d.join(format!("{}.json", template_id)).exists())
        .unwrap_or(false)
}

/// List all available templates with their metadata
///
/// Returns a list of (id, name, description) tuples
pub fn list_templates() -> Vec<(String, String, String)> {
    let mut templates = Vec::new();

    for id in list_template_ids() {
        match get_template(&id) {
            Ok(template) => {
                templates.push((id, template.name, template.description));
            }
            Err(e) => {
                warn!("Failed to load template '{}': {}", id, e);
            }
        }
    }

    templates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_override_takes_precedence_and_preserves_format_hint() {
        let dir = tempfile::tempdir().unwrap();
        let id = "daily_standup";
        let original = get_template_from(id, dir.path()).unwrap();
        let mut edited = original.clone();
        edited.name = "Renamed standup".into();
        edited.sections[0].example_item_format = Some("- Example".into());
        write_custom_template(dir.path(), id, &serde_json::to_string(&edited).unwrap()).unwrap();

        let resolved = get_template_from(id, dir.path()).unwrap();
        assert_eq!(resolved.name, edited.name);
        assert_eq!(resolved.sections[0].example_item_format.as_deref(), Some("- Example"));

        std::fs::remove_file(dir.path().join("daily_standup.json")).unwrap();
        assert_eq!(get_template_from(id, dir.path()).unwrap().name, original.name);
    }

    #[test]
    fn test_get_builtin_template() {
        let template = get_template("daily_standup");
        assert!(template.is_ok());

        let template = template.unwrap();
        assert_eq!(template.name, "Daily Standup");
        assert!(!template.sections.is_empty());
    }

    #[test]
    fn test_get_nonexistent_template() {
        let result = get_template("nonexistent_template");
        assert!(result.is_err());
    }

    #[test]
    fn test_list_template_ids() {
        let ids = list_template_ids();
        assert!(ids.contains(&"daily_standup".to_string()));
        assert!(ids.contains(&"standard_meeting".to_string()));
    }

    #[test]
    fn test_validate_invalid_json() {
        let result = validate_and_parse_template("invalid json");
        assert!(result.is_err());
    }
}
