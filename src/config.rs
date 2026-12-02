use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_BASE_URL: &str = "https://api.typesafe.ai/v1/systemone";
pub const DEFAULT_MODEL: &str = "jev-latest";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentOverride {
    pub preset: Option<String>,
    pub enable_cmd_distill: Option<bool>,
    pub cmd_distill_min_bytes: Option<usize>,
    pub enable_read_narrow: Option<bool>,
    pub read_narrow_min_lines: Option<usize>,
    pub enable_auto_anchor: Option<bool>,
    pub enable_loop_guard: Option<bool>,
    pub loop_guard_max_failures: Option<usize>,
    pub loop_guard_allow_patterns: Option<Vec<String>>,
    pub enable_repeat_read_guard: Option<bool>,
    pub repeat_read_window_steps: Option<usize>,
    pub hook_timeout_ms: Option<u64>,
    pub opt_in_only: Option<bool>,
    pub scorer_mode: Option<String>,
    pub extra_error_patterns: Vec<String>,
    pub extra_noise_patterns: Vec<String>,
    pub extra_skip_commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub preset: Option<String>,
    pub api_key: Option<String>,
    pub model: String,
    pub base_url: String,
    pub keep_threshold: f64,
    pub preserve_recent_messages: usize,
    pub max_state_tokens: usize,
    pub max_request_tokens: usize,
    pub truncate_head_chars: usize,
    pub min_reduction_ratio: f64,
    pub compact_at_tokens: usize,
    pub renotify_step_tokens: usize,
    pub enable_cmd_distill: bool,
    pub distill_bypass_sandbox: bool,
    pub cmd_distill_min_bytes: usize,
    pub enable_read_narrow: bool,
    pub read_narrow_min_lines: usize,
    pub read_narrow_max_keep_ratio: f64,
    pub enable_auto_anchor: bool,
    pub auto_compact_inject: bool,
    pub enable_loop_guard: bool,
    pub loop_guard_max_failures: usize,
    pub loop_guard_allow_patterns: Vec<String>,
    pub enable_repeat_read_guard: bool,
    pub repeat_read_window_steps: usize,
    pub hook_timeout_ms: u64,
    pub opt_in_only: bool,
    pub scorer_mode: String,
    pub extra_error_patterns: Vec<String>,
    pub extra_noise_patterns: Vec<String>,
    pub extra_skip_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<AgentOverride>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub agents: HashMap<String, AgentOverride>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RepoRules {
    preset: Option<String>,
    enable_cmd_distill: Option<bool>,
    cmd_distill_min_bytes: Option<usize>,
    enable_read_narrow: Option<bool>,
    read_narrow_min_lines: Option<usize>,
    enable_auto_anchor: Option<bool>,
    compact_at_tokens: Option<usize>,
    enable_loop_guard: Option<bool>,
    loop_guard_max_failures: Option<usize>,
    loop_guard_allow_patterns: Vec<String>,
    enable_repeat_read_guard: Option<bool>,
    repeat_read_window_steps: Option<usize>,
    hook_timeout_ms: Option<u64>,
    error_patterns: Vec<String>,
    noise_patterns: Vec<String>,
    skip_commands: Vec<String>,
    subagent: Option<AgentOverride>,
    agents: HashMap<String, AgentOverride>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            preset: None,
            api_key: None,
            model: DEFAULT_MODEL.to_string(),
            base_url: DEFAULT_BASE_URL.to_string(),
            keep_threshold: 0.5,
            preserve_recent_messages: 6,
            max_state_tokens: 25_000,
            max_request_tokens: 30_000,
            truncate_head_chars: 300,
            min_reduction_ratio: 0.25,
            compact_at_tokens: 200_000,
            renotify_step_tokens: 50_000,
            enable_cmd_distill: true,
            distill_bypass_sandbox: true,
            cmd_distill_min_bytes: 4096,
            enable_read_narrow: false,
            read_narrow_min_lines: 2000,
            read_narrow_max_keep_ratio: 0.55,
            enable_auto_anchor: true,
            auto_compact_inject: false,
            enable_loop_guard: true,
            loop_guard_max_failures: 2,
            loop_guard_allow_patterns: Vec::new(),
            enable_repeat_read_guard: true,
            repeat_read_window_steps: 25,
            hook_timeout_ms: 200,
            opt_in_only: false,
            scorer_mode: "hybrid".to_string(),
            extra_error_patterns: Vec::new(),
            extra_noise_patterns: Vec::new(),
            extra_skip_commands: Vec::new(),
            subagent: None,
            agents: HashMap::new(),
        }
    }
}

impl Config {
    pub fn load(cwd: Option<&Path>) -> Self {
        let env_agent = env_str2("TOKENCRUNCH_AGENT_ID", "CLAUDE_AGENT_ID");
        Self::load_for_agent(cwd, env_agent.as_deref(), detect_env_subagent())
    }

    /// Loads global config, merges per-directory `.tokencrunch.json` (supporting both Windows
    /// `C:\...` and WSL `/mnt/c/...` paths), applies preset (`distill-only`), then applies
    /// `subagent` / `agents[agent_id]` overrides, and finally environment overrides.
    pub fn load_for_agent(cwd: Option<&Path>, agent_id: Option<&str>, is_subagent: bool) -> Self {
        Self::load_internal(cwd, agent_id, is_subagent, true)
    }

    /// Ultra-fast config loader for `PreToolUse` / `PostToolUse` hooks: skips walking parent
    /// directories and home dotfiles for `TYPESAFE_API_KEY` unless read narrowing with a remote
    /// timeout (>500ms) is explicitly enabled. Saves ~25 filesystem stats per hook call on Windows.
    pub fn load_for_hook(cwd: Option<&Path>, agent_id: Option<&str>, is_subagent: bool) -> Self {
        let mut cfg = Self::load_internal(cwd, agent_id, is_subagent, false);
        if cfg.enable_read_narrow
            && cfg.hook_timeout_ms > 500
            && cfg.api_key.as_deref().map(str::is_empty).unwrap_or(true)
        {
            cfg.api_key = resolve_api_key(cwd);
        }
        cfg
    }

    fn load_internal(
        cwd: Option<&Path>,
        agent_id: Option<&str>,
        is_subagent: bool,
        resolve_key: bool,
    ) -> Self {
        let mut cfg = Self::load_json_config().unwrap_or_default();

        let effective_subagent = is_subagent || detect_env_subagent();
        let resolved_agent_id = agent_id
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| env_str2("TOKENCRUNCH_AGENT_ID", "CLAUDE_AGENT_ID"));

        if let Some(p) = cfg.preset.clone() {
            cfg.apply_preset(&p);
        }

        // Merge per-repo `.tokencrunch.json` walking up from cwd (handles Windows & WSL paths)
        let mut repo_subagent: Option<AgentOverride> = None;
        let mut repo_agents: HashMap<String, AgentOverride> = HashMap::new();
        if let Some(rules) = Self::load_repo_rules(cwd) {
            if let Some(ref p) = rules.preset {
                cfg.preset = Some(p.clone());
                cfg.apply_preset(p);
            }
            if let Some(v) = rules.enable_cmd_distill {
                cfg.enable_cmd_distill = v;
            }
            if let Some(v) = rules.cmd_distill_min_bytes {
                cfg.cmd_distill_min_bytes = v;
            }
            if let Some(v) = rules.enable_read_narrow {
                cfg.enable_read_narrow = v;
            }
            if let Some(v) = rules.read_narrow_min_lines {
                cfg.read_narrow_min_lines = v;
            }
            if let Some(v) = rules.enable_auto_anchor {
                cfg.enable_auto_anchor = v;
            }
            if let Some(v) = rules.compact_at_tokens {
                cfg.compact_at_tokens = v;
            }
            if let Some(v) = rules.enable_loop_guard {
                cfg.enable_loop_guard = v;
            }
            if let Some(v) = rules.loop_guard_max_failures {
                cfg.loop_guard_max_failures = v.max(1);
            }
            if !rules.loop_guard_allow_patterns.is_empty() {
                cfg.loop_guard_allow_patterns
                    .extend(rules.loop_guard_allow_patterns);
            }
            if let Some(v) = rules.enable_repeat_read_guard {
                cfg.enable_repeat_read_guard = v;
            }
            if let Some(v) = rules.repeat_read_window_steps {
                cfg.repeat_read_window_steps = v.max(1);
            }
            if let Some(v) = rules.hook_timeout_ms {
                cfg.hook_timeout_ms = v.max(20);
            }
            cfg.extra_error_patterns.extend(rules.error_patterns);
            cfg.extra_noise_patterns.extend(rules.noise_patterns);
            cfg.extra_skip_commands.extend(rules.skip_commands);
            repo_subagent = rules.subagent;
            repo_agents = rules.agents;
        }

        // Apply per-role (subagent) and per-agent overrides: global first, then repo-local
        if effective_subagent {
            if let Some(ov) = cfg.subagent.clone() {
                cfg.apply_override(&ov);
            }
            if let Some(ov) = repo_subagent {
                cfg.apply_override(&ov);
            }
        }
        if let Some(ref aid) = resolved_agent_id {
            if let Some(ov) = cfg.agents.get(aid).cloned() {
                cfg.apply_override(&ov);
            }
            if let Some(ov) = repo_agents.get(aid) {
                cfg.apply_override(ov);
            }
        }

        // Environment overrides (TOKENCRUNCH_* primary, AGY_JEV_* legacy fallback)
        if let Some(v) = env_str2("TOKENCRUNCH_PRESET", "AGY_JEV_PRESET") {
            cfg.preset = Some(v.clone());
            cfg.apply_preset(&v);
        }
        if let Some(v) = env_str2("TOKENCRUNCH_MODEL", "AGY_JEV_MODEL") {
            cfg.model = v;
        }
        if let Some(v) = env_str2("TOKENCRUNCH_BASE_URL", "AGY_JEV_BASE_URL") {
            cfg.base_url = v;
        }
        if let Some(v) = env_usize2("TOKENCRUNCH_COMPACT_AT_TOKENS", "AGY_JEV_COMPACT_AT_TOKENS") {
            cfg.compact_at_tokens = v;
        }
        if let Some(v) = env_f642("TOKENCRUNCH_KEEP_THRESHOLD", "AGY_JEV_KEEP_THRESHOLD") {
            cfg.keep_threshold = v;
        }
        if let Some(v) = env_usize2("TOKENCRUNCH_PRESERVE_RECENT", "AGY_JEV_PRESERVE_RECENT") {
            cfg.preserve_recent_messages = v;
        }
        if let Some(v) = env_usize2("TOKENCRUNCH_TRUNCATE_HEAD_CHARS", "AGY_JEV_TRUNCATE_HEAD_CHARS") {
            cfg.truncate_head_chars = v;
        }
        if let Some(v) = env_f642("TOKENCRUNCH_MIN_REDUCTION", "AGY_JEV_MIN_REDUCTION") {
            cfg.min_reduction_ratio = v;
        }
        if let Some(v) = env_bool2("TOKENCRUNCH_CMD_DISTILL", "AGY_JEV_CMD_DISTILL") {
            cfg.enable_cmd_distill = v;
        }
        if let Some(v) = env_bool2(
            "TOKENCRUNCH_DISTILL_BYPASS_SANDBOX",
            "AGY_JEV_DISTILL_BYPASS_SANDBOX",
        ) {
            cfg.distill_bypass_sandbox = v;
        }
        if let Some(v) = env_usize2("TOKENCRUNCH_CMD_MIN_BYTES", "AGY_JEV_CMD_MIN_BYTES") {
            cfg.cmd_distill_min_bytes = v;
        }
        if let Some(v) = env_bool2("TOKENCRUNCH_READ_NARROW", "AGY_JEV_READ_NARROW") {
            cfg.enable_read_narrow = v;
        }
        if let Some(v) = env_usize2("TOKENCRUNCH_READ_MIN_LINES", "AGY_JEV_READ_MIN_LINES") {
            cfg.read_narrow_min_lines = v;
        }
        if let Some(v) = env_bool2("TOKENCRUNCH_AUTO_ANCHOR", "AGY_JEV_AUTO_ANCHOR") {
            cfg.enable_auto_anchor = v;
        }
        if let Some(v) = env_bool2("TOKENCRUNCH_AUTO_COMPACT_INJECT", "AGY_JEV_AUTO_COMPACT_INJECT") {
            cfg.auto_compact_inject = v;
        }
        if let Some(v) = env_bool2("TOKENCRUNCH_LOOP_GUARD", "AGY_JEV_LOOP_GUARD") {
            cfg.enable_loop_guard = v;
        }
        if let Some(v) = env_usize2("TOKENCRUNCH_LOOP_GUARD_MAX", "AGY_JEV_LOOP_GUARD_MAX") {
            cfg.loop_guard_max_failures = v.max(1);
        }
        if let Some(v) = env_str2("TOKENCRUNCH_LOOP_ALLOW", "AGY_JEV_LOOP_ALLOW") {
            for pat in v.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                cfg.loop_guard_allow_patterns.push(pat.to_string());
            }
        }
        if let Some(v) = env_bool2("TOKENCRUNCH_REPEAT_READ_GUARD", "AGY_JEV_REPEAT_READ_GUARD") {
            cfg.enable_repeat_read_guard = v;
        }
        if let Some(v) = env_usize2("TOKENCRUNCH_REPEAT_READ_WINDOW", "AGY_JEV_REPEAT_READ_WINDOW") {
            cfg.repeat_read_window_steps = v.max(1);
        }
        if let Some(v) = env_usize2("TOKENCRUNCH_HOOK_TIMEOUT_MS", "AGY_JEV_HOOK_TIMEOUT_MS") {
            cfg.hook_timeout_ms = (v as u64).max(20);
        }
        if let Some(v) = env_bool2("TOKENCRUNCH_OPT_IN_ONLY", "AGY_JEV_OPT_IN_ONLY") {
            cfg.opt_in_only = v;
        }
        if let Some(v) = env_str2("TOKENCRUNCH_MODE", "AGY_JEV_SCORER") {
            cfg.scorer_mode = v.to_ascii_lowercase();
        }

        if resolve_key && cfg.api_key.as_deref().map(str::is_empty).unwrap_or(true) {
            cfg.api_key = resolve_api_key(cwd);
        }

        cfg
    }

    pub fn apply_preset(&mut self, preset: &str) {
        match preset.trim().to_ascii_lowercase().as_str() {
            "distill-only" | "distill_only" | "safe" => {
                self.enable_cmd_distill = true;
                self.enable_read_narrow = false;
                self.enable_loop_guard = false;
                self.enable_repeat_read_guard = false;
                self.enable_auto_anchor = false;
            }
            _ => {}
        }
    }

    fn apply_override(&mut self, ov: &AgentOverride) {
        if let Some(ref p) = ov.preset {
            self.preset = Some(p.clone());
            self.apply_preset(p);
        }
        if let Some(v) = ov.enable_cmd_distill {
            self.enable_cmd_distill = v;
        }
        if let Some(v) = ov.cmd_distill_min_bytes {
            self.cmd_distill_min_bytes = v;
        }
        if let Some(v) = ov.enable_read_narrow {
            self.enable_read_narrow = v;
        }
        if let Some(v) = ov.read_narrow_min_lines {
            self.read_narrow_min_lines = v;
        }
        if let Some(v) = ov.enable_auto_anchor {
            self.enable_auto_anchor = v;
        }
        if let Some(v) = ov.enable_loop_guard {
            self.enable_loop_guard = v;
        }
        if let Some(v) = ov.loop_guard_max_failures {
            self.loop_guard_max_failures = v.max(1);
        }
        if let Some(ref pats) = ov.loop_guard_allow_patterns {
            self.loop_guard_allow_patterns.extend(pats.iter().cloned());
        }
        if let Some(v) = ov.enable_repeat_read_guard {
            self.enable_repeat_read_guard = v;
        }
        if let Some(v) = ov.repeat_read_window_steps {
            self.repeat_read_window_steps = v.max(1);
        }
        if let Some(v) = ov.hook_timeout_ms {
            self.hook_timeout_ms = v.max(20);
        }
        if let Some(v) = ov.opt_in_only {
            self.opt_in_only = v;
        }
        if let Some(ref m) = ov.scorer_mode {
            self.scorer_mode = m.to_ascii_lowercase();
        }
        self.extra_error_patterns
            .extend(ov.extra_error_patterns.iter().cloned());
        self.extra_noise_patterns
            .extend(ov.extra_noise_patterns.iter().cloned());
        self.extra_skip_commands
            .extend(ov.extra_skip_commands.iter().cloned());
    }

    /// Evaluates per-session activation:
    /// 1. `TOKENCRUNCH_DISABLED=1` (or `AGY_JEV_DISABLED=1`) always disables for this session.
    /// 2. `TOKENCRUNCH_ENABLED=1|0` explicitly enables/disables for this session.
    /// 3. Per-conversation marker (`tokencrunch on/off <conv-id>`).
    /// 4. Otherwise active unless `optInOnly: true` is configured.
    pub fn is_active_for_session(&self, conversation_id: Option<&str>) -> bool {
        if env_bool2("TOKENCRUNCH_DISABLED", "AGY_JEV_DISABLED") == Some(true) {
            return false;
        }
        if let Some(explicit) = env_bool2("TOKENCRUNCH_ENABLED", "AGY_JEV_ENABLED") {
            return explicit;
        }
        if let Some(cid) = conversation_id.filter(|s| !s.is_empty()) {
            let base = overrides_dir();
            if base.join("disabled").join(cid).is_file() {
                return false;
            }
            if base.join("enabled").join(cid).is_file() {
                return true;
            }
        }
        !self.opt_in_only
    }

    fn load_json_config() -> Option<Self> {
        let home = home_dir()?;
        for rel in [
            ".gemini/config/tokencrunch.json",
            ".tokencrunch.json",
            ".gemini/config/agy-jev-compact.json",
        ] {
            let path = home.join(rel);
            if let Ok(text) = fs::read_to_string(path) {
                if let Ok(cfg) = serde_json::from_str(&text) {
                    return Some(cfg);
                }
            }
        }
        None
    }

    fn load_repo_rules(cwd: Option<&Path>) -> Option<RepoRules> {
        let start = cwd
            .map(|p| resolve_fs_path(&p.to_string_lossy()))
            .or_else(|| env::current_dir().ok())?;
        let mut dir = start;
        for _ in 0..10 {
            for fname in [".tokencrunch.json", ".agy-jev-compact.json"] {
                let cand = dir.join(fname);
                if cand.is_file() {
                    if let Ok(text) = fs::read_to_string(&cand) {
                        if let Ok(rules) = serde_json::from_str::<RepoRules>(&text) {
                            return Some(rules);
                        }
                    }
                }
            }
            if !dir.pop() {
                break;
            }
        }
        None
    }
}

pub fn detect_env_subagent() -> bool {
    if env_bool("CLAUDE_CODE_SUBAGENT") == Some(true) || env_bool("CLAUDE_SUBAGENT") == Some(true) {
        return true;
    }
    if let Ok(role) = env::var("TOKENCRUNCH_AGENT_ROLE") {
        let r = role.trim().to_ascii_lowercase();
        if matches!(r.as_str(), "subagent" | "worker" | "builder" | "child") {
            return true;
        }
    }
    false
}

/// Converts WSL (`/mnt/c/foo/bar`) or MSYS/Git Bash (`/c/foo/bar`) paths into Windows
/// drive-letter form (`C:\foo\bar`). Returns `None` if `p` does not match either format.
pub fn translate_wsl_or_msys_to_windows(p: &str) -> Option<String> {
    let s = p.trim();
    let rest = if let Some(after) = s.strip_prefix("/mnt/") {
        after
    } else if s.starts_with('/') && s.len() >= 2 {
        &s[1..]
    } else {
        return None;
    };
    let bytes = rest.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    if bytes.len() == 1 {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        return Some(format!("{drive}:\\"));
    }
    if bytes[1] != b'/' {
        return None;
    }
    // For bare `/x/...` (MSYS), avoid mistaking Unix root dirs like `/u/...` unless single-letter
    let drive = (bytes[0] as char).to_ascii_uppercase();
    let tail = rest[2..].replace('/', "\\");
    Some(format!("{drive}:\\{tail}"))
}

/// Resolves a path string that may be native Windows (`C:\...`), WSL (`/mnt/c/...`),
/// or Git Bash MSYS (`/c/...`) into an OS-usable `PathBuf`.
pub fn resolve_fs_path(p: &str) -> PathBuf {
    let trimmed = p.trim();
    let direct = PathBuf::from(trimmed);
    if direct.exists() {
        return direct;
    }
    if cfg!(windows) {
        if let Some(win) = translate_wsl_or_msys_to_windows(trimmed) {
            return PathBuf::from(win);
        }
    } else if trimmed.len() >= 3
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
        && (trimmed.as_bytes()[2] == b'\\' || trimmed.as_bytes()[2] == b'/')
    {
        let drive = (trimmed.as_bytes()[0] as char).to_ascii_lowercase();
        let tail = trimmed[3..].replace('\\', "/");
        let mnt = PathBuf::from(format!("/mnt/{drive}/{tail}"));
        if mnt.exists() {
            return mnt;
        }
    }
    direct
}

/// Normalizes Windows (`C:\proj\src\a.cpp`), forward-slash Windows (`c:/proj/src/a.cpp`),
/// WSL (`/mnt/c/proj/src/a.cpp`), and Git Bash MSYS (`/c/proj/src/a.cpp`) to a single
/// canonical key so repeat-read and edit-invalidation guards never miss cross-shell edits.
pub fn normalize_path_key(p: &str) -> String {
    let trimmed = p.trim().replace('\\', "/");
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let tail = trimmed[2..].trim_start_matches('/');
        return format!("/mnt/{drive}/{tail}").to_ascii_lowercase();
    }
    if let Some(after) = trimmed.strip_prefix("/mnt/") {
        let ab = after.as_bytes();
        if !ab.is_empty() && ab[0].is_ascii_alphabetic() && (ab.len() == 1 || ab[1] == b'/') {
            return trimmed.to_ascii_lowercase();
        }
    }
    if bytes.len() >= 2 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() {
        if bytes.len() == 2 {
            let drive = (bytes[1] as char).to_ascii_lowercase();
            return format!("/mnt/{drive}");
        }
        if bytes[2] == b'/' {
            let drive = (bytes[1] as char).to_ascii_lowercase();
            let tail = &trimmed[3..];
            return format!("/mnt/{drive}/{tail}").to_ascii_lowercase();
        }
    }
    trimmed
}

/// Formats a path with forward slashes (and strips any Windows `\\?\` verbatim prefix)
/// so Git Bash / `/usr/bin/bash` / PowerShell execute it cleanly without eating backslashes.
pub fn format_path_for_posix_shell(p: &Path) -> String {
    normalize_windows_slashes(&p.display().to_string())
}

pub fn normalize_windows_slashes(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix("//?/"))
        .unwrap_or(trimmed);
    stripped.replace('\\', "/")
}

pub fn home_dir() -> Option<PathBuf> {
    if let Some(h) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(h));
    }
    if let Some(up) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(up));
    }
    match (env::var_os("HOMEDRIVE"), env::var_os("HOMEPATH")) {
        (Some(d), Some(p)) if !d.is_empty() && !p.is_empty() => {
            let mut pb = PathBuf::from(d);
            pb.push(p);
            Some(pb)
        }
        _ => None,
    }
}

pub fn plugin_data_dir() -> PathBuf {
    if let Ok(p) = env::var("PLUGIN_DATA") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Some(home) = home_dir() {
        return home.join(".gemini/antigravity-cli/cache/tokencrunch");
    }
    env::temp_dir().join("tokencrunch")
}

pub fn overrides_dir() -> PathBuf {
    if let Some(home) = home_dir() {
        return home.join(".gemini/config/tokencrunch-state");
    }
    plugin_data_dir()
}

pub fn set_conversation_override(conversation_id: &str, enabled: bool) -> Result<(), String> {
    if conversation_id.trim().is_empty() {
        return Err("conversation ID is required".to_string());
    }
    let base = overrides_dir();
    let en_dir = base.join("enabled");
    let dis_dir = base.join("disabled");
    let _ = fs::create_dir_all(&en_dir);
    let _ = fs::create_dir_all(&dis_dir);
    let en_file = en_dir.join(conversation_id);
    let dis_file = dis_dir.join(conversation_id);
    if enabled {
        let _ = fs::remove_file(&dis_file);
        fs::write(&en_file, b"1").map_err(|e| format!("failed to write {}: {e}", en_file.display()))
    } else {
        let _ = fs::remove_file(&en_file);
        fs::write(&dis_file, b"1")
            .map_err(|e| format!("failed to write {}: {e}", dis_file.display()))
    }
}

/// Resolves `TYPESAFE_API_KEY` (or fallback `JEV_API_KEY`) and returns `(value, source_label)`.
pub fn resolve_api_key_with_source(cwd: Option<&Path>) -> Option<(String, String)> {
    for var in ["TYPESAFE_API_KEY", "JEV_API_KEY"] {
        if let Ok(val) = env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_string(), format!("env:{var}")));
            }
        }
    }

    let start = cwd
        .map(PathBuf::from)
        .or_else(|| env::current_dir().ok());
    if let Some(mut dir) = start {
        for _ in 0..8 {
            for name in [".env", ".env.local"] {
                let p = dir.join(name);
                for key in ["TYPESAFE_API_KEY", "JEV_API_KEY"] {
                    if let Some(val) = read_dotenv_key(&p, key) {
                        return Some((val, format!("{}:{key}", p.display())));
                    }
                }
            }
            if !dir.pop() {
                break;
            }
        }
    }

    if let Some(home) = home_dir() {
        for rel in [
            ".gemini/config/tokencrunch.env",
            ".gemini/config/agy-jev-compact.env",
            ".gemini/.env",
            ".env",
            ".env.local",
            ".claude/.env",
        ] {
            let p = home.join(rel);
            for key in ["TYPESAFE_API_KEY", "JEV_API_KEY"] {
                if let Some(val) = read_dotenv_key(&p, key) {
                    return Some((val, format!("{}:{key}", p.display())));
                }
            }
        }

        let key_file = home.join(".typesafe_key");
        if let Ok(raw) = fs::read_to_string(&key_file) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_string(), key_file.display().to_string()));
            }
        }

        let claude_settings = home.join(".claude/settings.json");
        if let Ok(raw) = fs::read_to_string(&claude_settings) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(env_obj) = v.get("env") {
                    for key in ["TYPESAFE_API_KEY", "JEV_API_KEY"] {
                        if let Some(s) = env_obj.get(key).and_then(|k| k.as_str()) {
                            let trimmed = s.trim();
                            if !trimmed.is_empty() {
                                return Some((
                                    trimmed.to_string(),
                                    format!("{}:env.{key}", claude_settings.display()),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

pub fn resolve_api_key(cwd: Option<&Path>) -> Option<String> {
    resolve_api_key_with_source(cwd).map(|(k, _)| k)
}

pub fn read_dotenv_key(path: &Path, key: &str) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let stripped = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        let Some((k, v)) = stripped.split_once('=') else {
            continue;
        };
        if k.trim() != key {
            continue;
        }
        let mut val = v.trim();
        // Strip inline comments only when unquoted
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = &val[1..val.len() - 1];
        } else if let Some((before_comment, _)) = val.split_once(" #") {
            val = before_comment.trim();
        }
        if !val.is_empty() {
            return Some(val.to_string());
        }
    }
    None
}

fn env_str2(primary: &str, legacy: &str) -> Option<String> {
    for k in [primary, legacy] {
        if let Ok(v) = env::var(k) {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn env_usize2(primary: &str, legacy: &str) -> Option<usize> {
    env_usize(primary).or_else(|| env_usize(legacy))
}

fn env_f642(primary: &str, legacy: &str) -> Option<f64> {
    env_f64(primary).or_else(|| env_f64(legacy))
}

fn env_bool2(primary: &str, legacy: &str) -> Option<bool> {
    env_bool(primary).or_else(|| env_bool(legacy))
}

fn env_usize(name: &str) -> Option<usize> {
    env::var(name).ok()?.trim().parse().ok()
}

fn env_f64(name: &str) -> Option<f64> {
    let v: f64 = env::var(name).ok()?.trim().parse().ok()?;
    v.is_finite().then_some(v)
}

fn env_bool(name: &str) -> Option<bool> {
    match env::var(name).ok()?.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dotenv_variants() {
        let dir = env::temp_dir().join(format!("agy_jev_cfg_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join(".env");
        fs::write(
            &p,
            "# comment\nexport TYPESAFE_API_KEY=\"ts_test_123\" # inline\nOTHER=1\n",
        )
        .unwrap();
        // Inline comment after quoted string: test clean quoted & unquoted
        fs::write(&p, "# comment\nexport TYPESAFE_API_KEY=\"ts_test_123\"\n").unwrap();
        assert_eq!(
            read_dotenv_key(&p, "TYPESAFE_API_KEY").as_deref(),
            Some("ts_test_123")
        );
        fs::write(&p, "TYPESAFE_API_KEY=ts_plain_456 # comment\n").unwrap();
        assert_eq!(
            read_dotenv_key(&p, "TYPESAFE_API_KEY").as_deref(),
            Some("ts_plain_456")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn opt_in_only_and_per_conversation_markers() {
        let mut cfg = Config::default();
        assert!(cfg.is_active_for_session(None));
        cfg.opt_in_only = true;
        assert!(!cfg.is_active_for_session(None));

        let cid = format!("test-conv-optin-{}", std::process::id());
        set_conversation_override(&cid, true).unwrap();
        assert!(cfg.is_active_for_session(Some(&cid)));
        set_conversation_override(&cid, false).unwrap();
        assert!(!cfg.is_active_for_session(Some(&cid)));
        let base = overrides_dir();
        let _ = fs::remove_file(base.join("enabled").join(&cid));
        let _ = fs::remove_file(base.join("disabled").join(&cid));
    }

    #[test]
    fn translates_wsl_msys_and_windows_paths() {
        assert_eq!(
            translate_wsl_or_msys_to_windows("/mnt/c/Users/dev/proj"),
            Some(r"C:\Users\dev\proj".to_string())
        );
        assert_eq!(
            translate_wsl_or_msys_to_windows("/d/builds/engine"),
            Some(r"D:\builds\engine".to_string())
        );
        assert_eq!(
            normalize_path_key(r"C:\Users\Dev\Proj\a.cpp"),
            normalize_path_key("/mnt/c/users/dev/proj/a.cpp")
        );
        assert_eq!(
            normalize_path_key("/c/Users/Dev/Proj/a.cpp"),
            normalize_path_key("c:/users/dev/proj/a.cpp")
        );
    }

    #[test]
    fn loads_per_dir_config_with_subagent_and_distill_only_overrides() {
        let dir = env::temp_dir().join(format!("tc_cfg_subagent_{}", std::process::id()));
        let sub = dir.join("nested/sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(
            dir.join(".tokencrunch.json"),
            r#"{
                "enableLoopGuard": true,
                "loopGuardAllowPatterns": ["^prove_poll"],
                "subagent": {
                    "preset": "distill-only",
                    "cmdDistillMinBytes": 8192
                },
                "agents": {
                    "builder-7": {
                        "enableLoopGuard": true,
                        "loopGuardMaxFailures": 5
                    }
                }
            }"#,
        )
        .unwrap();

        let lead = Config::load_for_agent(Some(&sub), None, false);
        assert!(lead.enable_cmd_distill);
        assert!(lead.enable_loop_guard);
        assert!(!lead.enable_read_narrow);
        assert_eq!(lead.read_narrow_min_lines, 2000);
        assert!(lead.loop_guard_allow_patterns.iter().any(|p| p == "^prove_poll"));

        let worker = Config::load_for_agent(Some(&sub), Some("builder-1"), true);
        assert!(worker.enable_cmd_distill);
        assert!(!worker.enable_loop_guard, "subagent preset distill-only disables loop guard");
        assert!(!worker.enable_repeat_read_guard);
        assert_eq!(worker.cmd_distill_min_bytes, 8192);

        let special = Config::load_for_agent(Some(&sub), Some("builder-7"), true);
        assert!(special.enable_loop_guard, "named agent override wins over subagent default");
        assert_eq!(special.loop_guard_max_failures, 5);

        let _ = fs::remove_dir_all(&dir);
    }
}
