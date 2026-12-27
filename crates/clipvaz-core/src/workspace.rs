//! Pure domain rules for Lightweight Workspaces (Context Profiles) and
//! Presentation / Clean Mode (`clipvaz-core`: zero IO, zero Win32, zero SQL).

/// Stable ID of the built-in default workspace (cannot be deleted, only renamed).
pub const DEFAULT_WORKSPACE_ID: &str = "default";
/// Default display name seeded for the `'default'` workspace.
pub const DEFAULT_WORKSPACE_NAME: &str = "Personal";
/// Hard cap on total workspaces to keep management lightweight (no pagination/search needed).
pub const MAX_WORKSPACES: usize = 5;
/// Maximum UTF-8 character count for a workspace display name.
pub const MAX_WORKSPACE_NAME_CHARS: usize = 24;

/// Preset status-dot accent colors for workspaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspaceAccent {
    Emerald,
    Amber,
    Sky,
    Violet,
    Rose,
}

impl WorkspaceAccent {
    pub const ALL: [Self; 5] = [
        Self::Emerald,
        Self::Amber,
        Self::Sky,
        Self::Violet,
        Self::Rose,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Emerald => "emerald",
            Self::Amber => "amber",
            Self::Sky => "sky",
            Self::Violet => "violet",
            Self::Rose => "rose",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "amber" => Self::Amber,
            "sky" => Self::Sky,
            "violet" => Self::Violet,
            "rose" => Self::Rose,
            _ => Self::Emerald,
        }
    }

    pub const fn rgb_hex(self) -> u32 {
        match self {
            Self::Emerald => 0x10B981,
            Self::Amber => 0xF59E0B,
            Self::Sky => 0x38BDF8,
            Self::Violet => 0xA78BFA,
            Self::Rose => 0xFB7185,
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Emerald => Self::Amber,
            Self::Amber => Self::Sky,
            Self::Sky => Self::Violet,
            Self::Violet => Self::Rose,
            Self::Rose => Self::Emerald,
        }
    }
}

/// Validates and trims a workspace display name.
pub fn validate_workspace_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Workspace name cannot be empty");
    }
    if trimmed.chars().count() > MAX_WORKSPACE_NAME_CHARS {
        return Err("Workspace name is too long (max 24 chars)");
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Workspace name contains invalid characters");
    }
    Ok(trimmed.to_owned())
}

/// Builds a stable lowercase ASCII slug from a workspace name (never collides with `"default"`).
pub fn slugify_workspace_id(name: &str, existing_ids: &[&str]) -> String {
    let mut base = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !base.is_empty() {
            base.push('-');
            prev_dash = true;
        }
        if base.len() >= 28 {
            break;
        }
    }
    while base.ends_with('-') {
        base.pop();
    }
    if base.is_empty() || base == DEFAULT_WORKSPACE_ID {
        base = "ws".to_owned();
    }
    if !existing_ids.contains(&base.as_str()) {
        return base;
    }
    for n in 2..=99 {
        let cand = format!("{base}-{n}");
        if !existing_ids.contains(&cand.as_str()) {
            return cand;
        }
    }
    format!("{base}-x")
}

/// Active Presentation / Clean Mode session state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanSession {
    pub started_ms: i64,
    pub allow_pins_templates: bool,
}

/// Invisible-by-default rule: returns `false` (0px UI overhead) when the user only has
/// the single `'default'` workspace and Presentation / Clean Mode is inactive.
pub const fn should_show_workspace_ui(workspace_count: usize, clean_active: bool) -> bool {
    workspace_count > 1 || clean_active
}

/// Parsed search-bar workspace / clean-mode command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceCommand {
    /// Switch workspace by name or ID prefix (empty = cycle next).
    Switch(String),
    /// Toggle Presentation / Clean Mode on or off.
    ToggleCleanMode,
}

/// Recognizes `/ws`, `>ws`, `/present`, `/clean`, `>present`, `>clean`, and quick aliases
/// (`>work`, `>personal`) strictly at the start of the search query.
pub fn parse_workspace_command(raw_query: &str) -> Option<WorkspaceCommand> {
    let q = raw_query.trim();
    let rest = q.strip_prefix('/').or_else(|| q.strip_prefix('>'))?;
    let low = rest.trim().to_ascii_lowercase();
    if low == "present" || low == "clean" {
        return Some(WorkspaceCommand::ToggleCleanMode);
    }
    if low == "ws" {
        return Some(WorkspaceCommand::Switch(String::new()));
    }
    if let Some(arg) = low.strip_prefix("ws ") {
        return Some(WorkspaceCommand::Switch(arg.trim().to_owned()));
    }
    if low == "work" || low == "personal" {
        return Some(WorkspaceCommand::Switch(low));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_is_invisible_by_default() {
        assert!(!should_show_workspace_ui(1, false));
        assert!(!should_show_workspace_ui(0, false));
        assert!(should_show_workspace_ui(2, false));
        assert!(should_show_workspace_ui(1, true));
    }

    #[test]
    fn name_validation_and_slug_dedup_work() {
        assert_eq!(validate_workspace_name("  Work  ").unwrap(), "Work");
        assert!(validate_workspace_name("   ").is_err());
        assert!(validate_workspace_name(&"a".repeat(25)).is_err());
        assert!(validate_workspace_name("a\nb").is_err());

        assert_eq!(slugify_workspace_id("Client A!", &["default"]), "client-a");
        assert_eq!(
            slugify_workspace_id("Default", &["default"]),
            "ws",
            "must never collide with built-in default"
        );
        assert_eq!(slugify_workspace_id("Work", &["default", "work"]), "work-2");
    }

    #[test]
    fn accent_presets_and_command_parser_work() {
        assert_eq!(
            WorkspaceAccent::from_str_lossy("AMBER"),
            WorkspaceAccent::Amber
        );
        assert_eq!(
            WorkspaceAccent::from_str_lossy("unknown"),
            WorkspaceAccent::Emerald
        );
        assert_eq!(
            parse_workspace_command("/ws work"),
            Some(WorkspaceCommand::Switch("work".to_owned()))
        );
        assert_eq!(
            parse_workspace_command(">ws"),
            Some(WorkspaceCommand::Switch(String::new()))
        );
        assert_eq!(
            parse_workspace_command(">work"),
            Some(WorkspaceCommand::Switch("work".to_owned()))
        );
        assert_eq!(
            parse_workspace_command("/present"),
            Some(WorkspaceCommand::ToggleCleanMode)
        );
        assert_eq!(
            parse_workspace_command(">clean"),
            Some(WorkspaceCommand::ToggleCleanMode)
        );
        assert_eq!(parse_workspace_command("hello world"), None);
    }
}
