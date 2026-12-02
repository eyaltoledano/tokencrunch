use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{home_dir, normalize_windows_slashes};
use crate::metrics::now_unix;

const EMBEDDED_PI_EXTENSION: &str = include_str!("../pi-extension/tokencrunch.ts");
const EMBEDDED_SKILL_MD: &str = include_str!("../.agents/skills/tokencrunch/SKILL.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeScope {
    User,
    Project,
    Local,
}

impl ClaudeScope {
    pub fn parse_from_args(args: &[String]) -> Result<Self, String> {
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--scope" && i + 1 < args.len() {
                return match args[i + 1].to_ascii_lowercase().as_str() {
                    "user" | "global" => Ok(Self::User),
                    "project" => Ok(Self::Project),
                    "local" => Ok(Self::Local),
                    other => Err(format!(
                        "unknown --scope '{other}' (use: user | project | local)"
                    )),
                };
            }
            if let Some(val) = args[i].strip_prefix("--scope=") {
                return match val.to_ascii_lowercase().as_str() {
                    "user" | "global" => Ok(Self::User),
                    "project" => Ok(Self::Project),
                    "local" => Ok(Self::Local),
                    other => Err(format!(
                        "unknown --scope '{other}' (use: user | project | local)"
                    )),
                };
            }
            i += 1;
        }
        Ok(Self::User)
    }

    pub fn settings_path(&self, home: &Path, cwd: &Path) -> PathBuf {
        match self {
            Self::User => home.join(".claude/settings.json"),
            Self::Project => cwd.join(".claude/settings.json"),
            Self::Local => cwd.join(".claude/settings.local.json"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetHarness {
    Agy,
    Claude,
    Codex,
    Pi,
    Omp,
    Skills,
}

impl TargetHarness {
    pub fn parse_list(args: &[String]) -> Result<Vec<Self>, String> {
        let mut positional = Vec::new();
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--scope" {
                i += 2;
                continue;
            }
            if args[i].starts_with('-') {
                i += 1;
                continue;
            }
            positional.push(args[i].as_str());
            i += 1;
        }
        if positional.is_empty() || positional.iter().any(|a| a.eq_ignore_ascii_case("all")) {
            return Ok(vec![
                Self::Agy,
                Self::Claude,
                Self::Codex,
                Self::Pi,
                Self::Omp,
                Self::Skills,
            ]);
        }
        let mut out = Vec::new();
        for a in positional {
            match a.to_ascii_lowercase().as_str() {
                "agy" | "antigravity" => out.push(Self::Agy),
                "claude" | "claude-code" => out.push(Self::Claude),
                "codex" => out.push(Self::Codex),
                "pi" => out.push(Self::Pi),
                "omp" | "oh-my-pi" => out.push(Self::Omp),
                "skill" | "skills" | "agents" => out.push(Self::Skills),
                other => {
                    return Err(format!(
                        "unknown harness '{other}' (use: all | agy | claude | codex | pi | omp | skills)"
                    ));
                }
            }
        }
        Ok(out)
    }
}

pub fn run_install(args: &[String]) -> Result<(), String> {
    let scope = ClaudeScope::parse_from_args(args)?;
    let distill_only_flag = args.iter().any(|a| a == "--distill-only");
    let targets = TargetHarness::parse_list(args)?;
    let explicit = targets.len() < 6;
    let home = home_dir().ok_or_else(|| "HOME / USERPROFILE not set".to_string())?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| home.clone());
    let cfg_check = crate::config::Config::load_for_hook(Some(&cwd), None, false);
    let distill_only = distill_only_flag
        || cfg_check
            .preset
            .as_deref()
            .map(|p| matches!(p.to_ascii_lowercase().as_str(), "distill-only" | "distill_only" | "safe"))
            .unwrap_or(false);
    let bin = resolve_bin_cmd();

    println!(
        "tokencrunch install (binary: {bin}, claude scope: {scope:?}{}):",
        if distill_only { ", mode: distill-only (PreToolUse:Bash only)" } else { "" }
    );
    let mut installed_any = false;

    for t in targets {
        match t {
            TargetHarness::Agy => {
                if !explicit && !home.join(".gemini").is_dir() && !cmd_exists("agy") {
                    continue;
                }
                match install_agy() {
                    Ok(msg) => {
                        println!("  [ok]   Antigravity (agy): {msg}");
                        installed_any = true;
                    }
                    Err(e) => println!("  [skip] Antigravity (agy): {e}"),
                }
            }
            TargetHarness::Claude => {
                if !explicit && !home.join(".claude").is_dir() && !cmd_exists("claude") {
                    continue;
                }
                match install_claude_with_mode(&home, &cwd, scope, &bin, distill_only) {
                    Ok(msg) => {
                        println!("  [ok]   Claude Code: {msg}");
                        installed_any = true;
                    }
                    Err(e) => println!("  [warn] Claude Code: {e}"),
                }
            }
            TargetHarness::Codex => {
                if !explicit && !home.join(".codex").is_dir() && !cmd_exists("codex") {
                    continue;
                }
                match install_codex(&home, &bin) {
                    Ok(msg) => {
                        println!("  [ok]   OpenAI Codex: {msg}");
                        installed_any = true;
                    }
                    Err(e) => println!("  [warn] OpenAI Codex: {e}"),
                }
            }
            TargetHarness::Pi => {
                if !explicit && !home.join(".pi").is_dir() && !cmd_exists("pi") {
                    continue;
                }
                let dst = home.join(".pi/agent/extensions/tokencrunch.ts");
                write_file_atomic_with_backup(&dst, EMBEDDED_PI_EXTENSION)?;
                println!(
                    "  [ok]   Pi (pi.dev): installed {} (run `/reload` inside Pi)",
                    dst.display()
                );
                installed_any = true;
            }
            TargetHarness::Omp => {
                if !explicit && !home.join(".omp").is_dir() && !cmd_exists("omp") {
                    continue;
                }
                let dst = home.join(".omp/agent/extensions/tokencrunch.ts");
                write_file_atomic_with_backup(&dst, EMBEDDED_PI_EXTENSION)?;
                println!(
                    "  [ok]   Oh-My-Pi (omp): installed {} (run `/reload` inside OMP)",
                    dst.display()
                );
                installed_any = true;
            }
            TargetHarness::Skills => {
                let dst = home.join(".agents/skills/tokencrunch/SKILL.md");
                write_file_atomic_with_backup(&dst, EMBEDDED_SKILL_MD)?;
                println!(
                    "  [ok]   Agent Skill: installed {} (works with Grokbot, Orca, Codex, Claude, Pi, agy)",
                    dst.display()
                );
                installed_any = true;
            }
        }
    }

    if !installed_any {
        println!("  No supported harnesses detected. Pass one explicitly, e.g. `tokencrunch install claude`.");
    }
    Ok(())
}

pub fn run_uninstall(args: &[String]) -> Result<(), String> {
    let scope = ClaudeScope::parse_from_args(args)?;
    let targets = TargetHarness::parse_list(args)?;
    let home = home_dir().ok_or_else(|| "HOME / USERPROFILE not set".to_string())?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| home.clone());
    println!("tokencrunch uninstall (claude scope: {scope:?}):");

    for t in targets {
        match t {
            TargetHarness::Agy => {
                if cmd_exists("agy") {
                    let st = Command::new("agy")
                        .args(["plugin", "uninstall", "tokencrunch"])
                        .status();
                    match st {
                        Ok(s) if s.success() => println!("  [ok]   Antigravity: uninstalled plugin"),
                        _ => println!("  [skip] Antigravity: plugin not installed"),
                    }
                }
            }
            TargetHarness::Claude => {
                let settings_path = scope.settings_path(&home, &cwd);
                let removed = uninstall_claude_path(&settings_path)?;
                if removed {
                    println!(
                        "  [ok]   Claude Code: removed tokencrunch hooks from {} (backup saved)",
                        settings_path.display()
                    );
                }
            }
            TargetHarness::Codex => {
                let removed = uninstall_codex(&home)?;
                if removed {
                    println!("  [ok]   OpenAI Codex: removed tokencrunch hooks/MCP entries");
                }
            }
            TargetHarness::Pi => {
                let p = home.join(".pi/agent/extensions/tokencrunch.ts");
                if p.is_file() {
                    let _ = fs::remove_file(&p);
                    println!("  [ok]   Pi: removed {}", p.display());
                }
            }
            TargetHarness::Omp => {
                let p = home.join(".omp/agent/extensions/tokencrunch.ts");
                if p.is_file() {
                    let _ = fs::remove_file(&p);
                    println!("  [ok]   Oh-My-Pi: removed {}", p.display());
                }
            }
            TargetHarness::Skills => {
                let dir = home.join(".agents/skills/tokencrunch");
                if dir.is_dir() {
                    let _ = fs::remove_dir_all(&dir);
                    println!("  [ok]   Agent Skill: removed {}", dir.display());
                }
            }
        }
    }
    Ok(())
}

fn resolve_bin_cmd() -> String {
    if cmd_exists("tokencrunch") {
        "tokencrunch".to_string()
    } else if let Ok(p) = std::env::current_exe() {
        normalize_windows_slashes(&p.display().to_string())
    } else {
        "tokencrunch".to_string()
    }
}

/// Formats a binary path for hook commands run via `/usr/bin/bash` (Git Bash on Windows)
/// or PowerShell/POSIX sh: converts `\` to `/` so bash never strips backslashes, strips
/// any `\\?\` prefix, and quotes paths containing whitespace or shell metacharacters.
pub fn format_hook_bin_cmd(bin: &str) -> String {
    let norm = normalize_windows_slashes(bin);
    if norm.chars().any(|c| c.is_whitespace() || matches!(c, '(' | ')' | '&' | ';')) {
        format!("\"{norm}\"")
    } else {
        norm
    }
}

fn cmd_exists(name: &str) -> bool {
    #[cfg(windows)]
    {
        Command::new("where")
            .arg(name)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        Command::new("sh")
            .args(["-c", &format!("command -v {name} >/dev/null 2>&1")])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// Hot-install safe writer: creates a timestamped backup of any existing file first,
/// writes to a sibling temporary file, and atomically renames into place so running
/// subagents never observe truncated JSON or partial config files.
fn write_file_atomic_with_backup(path: &Path, content: &str) -> Result<Option<PathBuf>, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let backup = if path.is_file() {
        let bak_name = format!(
            "{}.bak.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("settings"),
            now_unix()
        );
        let bak_path = path.with_file_name(bak_name);
        fs::copy(path, &bak_path)
            .map_err(|e| format!("backup {} -> {}: {e}", path.display(), bak_path.display()))?;
        Some(bak_path)
    } else {
        None
    };

    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("settings"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, content).map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
    if let Err(e) = fs::rename(&tmp_path, path) {
        // Windows rename-over-existing fallback (still backed up above)
        let res = fs::write(path, content);
        let _ = fs::remove_file(&tmp_path);
        res.map_err(|e2| format!("atomic replace {} failed ({e}; fallback: {e2})", path.display()))?;
    }
    Ok(backup)
}

fn install_agy() -> Result<String, String> {
    if !cmd_exists("agy") {
        return Err("`agy` CLI not on PATH".to_string());
    }
    let src = locate_plugin_root()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "https://github.com/eyaltoledano/tokencrunch".to_string());
    let st = Command::new("agy")
        .args(["plugin", "install", &src])
        .status()
        .map_err(|e| format!("failed launching `agy`: {e}"))?;
    if st.success() {
        Ok(format!("installed plugin from {src}"))
    } else {
        Err(format!("`agy plugin install` exited with {st}"))
    }
}

fn locate_plugin_root() -> Option<PathBuf> {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("plugin.json").is_file() {
            return Some(cwd);
        }
    }
    std::env::current_exe().ok().and_then(|p| {
        p.parent()
            .and_then(|a| a.parent())
            .and_then(|b| b.parent())
            .filter(|d| d.join("plugin.json").is_file())
            .map(PathBuf::from)
    })
}

#[allow(dead_code)]
pub fn install_claude(home: &Path, bin: &str) -> Result<String, String> {
    install_claude_scoped(home, home, ClaudeScope::User, bin)
}

pub fn install_claude_scoped(
    home: &Path,
    cwd: &Path,
    scope: ClaudeScope,
    bin: &str,
) -> Result<String, String> {
    install_claude_with_mode(home, cwd, scope, bin, false)
}

pub fn install_claude_with_mode(
    home: &Path,
    cwd: &Path,
    scope: ClaudeScope,
    bin: &str,
    distill_only: bool,
) -> Result<String, String> {
    let settings_path = scope.settings_path(home, cwd);
    let mut root: Value = fs::read_to_string(&settings_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    let Some(obj) = root.as_object_mut() else {
        return Err(format!("{} is not a JSON object", settings_path.display()));
    };
    let hooks = obj
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "hooks field is not an object".to_string())?;

    let hook_bin = format_hook_bin_cmd(bin);
    let hook_cmd = format!("{hook_bin} claude-hook");
    if distill_only {
        // Distill-only mode: ONLY hook PreToolUse:Bash — zero process spawns on Read/Edit/Write/PostToolUse
        upsert_hook_entry(hooks, "PreToolUse", "Bash", &hook_cmd, 10);
        if let Some(arr) = hooks.get_mut("PostToolUse").and_then(|v| v.as_array_mut()) {
            arr.retain(|item| !json_contains_tokencrunch(item));
        }
    } else {
        upsert_hook_entry(hooks, "PreToolUse", "Bash|Read", &hook_cmd, 10);
        upsert_hook_entry(hooks, "PostToolUse", "Bash|Edit|Write|MultiEdit", &hook_cmd, 5);
    }

    let bak = write_file_atomic_with_backup(
        &settings_path,
        &serde_json::to_string_pretty(&root).unwrap_or_default(),
    )?;

    let mut note = format!("wired hooks in {}", settings_path.display());
    if let Some(b) = bak {
        note.push_str(&format!(" (backup: {})", b.display()));
    }
    if scope == ClaudeScope::User && cmd_exists("claude") {
        let _ = Command::new("claude")
            .args(["mcp", "add", "tokencrunch", "--", bin, "mcp"])
            .output();
        note.push_str(" + registered MCP");
    }
    Ok(note)
}

#[allow(dead_code)]
pub fn uninstall_claude(home: &Path) -> Result<bool, String> {
    uninstall_claude_path(&home.join(".claude/settings.json"))
}

pub fn uninstall_claude_path(settings_path: &Path) -> Result<bool, String> {
    let Ok(raw) = fs::read_to_string(settings_path) else {
        return Ok(false);
    };
    let Ok(mut root) = serde_json::from_str::<Value>(&raw) else {
        return Ok(false);
    };
    let mut changed = false;
    if let Some(hooks) = root.get_mut("hooks").and_then(|v| v.as_object_mut()) {
        for ev in ["PreToolUse", "PostToolUse"] {
            if let Some(arr) = hooks.get_mut(ev).and_then(|v| v.as_array_mut()) {
                let before = arr.len();
                arr.retain(|item| !json_contains_tokencrunch(item));
                if arr.len() != before {
                    changed = true;
                }
            }
        }
    }
    if changed {
        write_file_atomic_with_backup(
            settings_path,
            &serde_json::to_string_pretty(&root).unwrap_or_default(),
        )?;
    }
    Ok(changed)
}

pub fn install_codex(home: &Path, bin: &str) -> Result<String, String> {
    let hooks_path = home.join(".codex/hooks.json");
    let mut root: Value = fs::read_to_string(&hooks_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({"hooks": {}}));
    let hooks = root
        .as_object_mut()
        .ok_or_else(|| "codex hooks.json is not an object".to_string())?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "codex hooks field is not an object".to_string())?;

    let hook_bin = format_hook_bin_cmd(bin);
    let hook_cmd = format!("{hook_bin} codex-hook");
    upsert_hook_entry(
        hooks,
        "PreToolUse",
        "Bash|shell|exec_command",
        &hook_cmd,
        10,
    );
    upsert_hook_entry(
        hooks,
        "PostToolUse",
        "Bash|shell|exec_command|apply_patch|Edit|Write",
        &hook_cmd,
        5,
    );
    write_file_atomic_with_backup(
        &hooks_path,
        &serde_json::to_string_pretty(&root).unwrap_or_default(),
    )?;

    // Also add MCP + features.hooks to ~/.codex/config.toml if absent
    let cfg_path = home.join(".codex/config.toml");
    let existing = fs::read_to_string(&cfg_path).unwrap_or_default();
    if !existing.contains("[mcp_servers.tokencrunch]") {
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        let toml_bin = normalize_windows_slashes(bin);
        updated.push_str(&format!(
            "\n# Added by tokencrunch install\n[mcp_servers.tokencrunch]\ncommand = \"{toml_bin}\"\nargs = [\"mcp\"]\n"
        ));
        write_file_atomic_with_backup(&cfg_path, &updated)?;
    }
    Ok(format!("wired {} + {}", hooks_path.display(), cfg_path.display()))
}

pub fn uninstall_codex(home: &Path) -> Result<bool, String> {
    let mut changed = false;
    let hooks_path = home.join(".codex/hooks.json");
    if let Ok(raw) = fs::read_to_string(&hooks_path) {
        if let Ok(mut root) = serde_json::from_str::<Value>(&raw) {
            if let Some(hooks) = root.get_mut("hooks").and_then(|v| v.as_object_mut()) {
                for ev in ["PreToolUse", "PostToolUse"] {
                    if let Some(arr) = hooks.get_mut(ev).and_then(|v| v.as_array_mut()) {
                        let before = arr.len();
                        arr.retain(|item| !json_contains_tokencrunch(item));
                        if arr.len() != before {
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                write_file_atomic_with_backup(
                    &hooks_path,
                    &serde_json::to_string_pretty(&root).unwrap_or_default(),
                )?;
            }
        }
    }
    Ok(changed)
}

fn upsert_hook_entry(
    hooks: &mut serde_json::Map<String, Value>,
    event: &str,
    matcher: &str,
    command: &str,
    timeout: u64,
) {
    let arr = hooks
        .entry(event)
        .or_insert_with(|| json!([]))
        .as_array_mut();
    let Some(arr) = arr else {
        return;
    };
    arr.retain(|item| !json_contains_tokencrunch(item));
    arr.push(json!({
        "matcher": matcher,
        "hooks": [{
            "type": "command",
            "command": command,
            "timeout": timeout
        }]
    }));
}

fn json_contains_tokencrunch(v: &Value) -> bool {
    let s = serde_json::to_string(v).unwrap_or_default();
    s.contains("tokencrunch") || s.contains("agy-jev-compact")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_and_codex_install_are_idempotent_and_reversible() {
        let tmp = std::env::temp_dir().join(format!("tc_install_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".claude")).unwrap();
        fs::create_dir_all(tmp.join(".codex")).unwrap();
        // Seed an unrelated user hook to confirm we preserve it
        fs::write(
            tmp.join(".claude/settings.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"my-linter"}]}]}}"#,
        )
        .unwrap();

        install_claude(&tmp, "tokencrunch").unwrap();
        install_claude(&tmp, "tokencrunch").unwrap(); // idempotent
        let after: Value =
            serde_json::from_str(&fs::read_to_string(tmp.join(".claude/settings.json")).unwrap())
                .unwrap();
        let pre = after["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2, "must keep user hook + exactly 1 tokencrunch hook");

        assert!(uninstall_claude(&tmp).unwrap());
        let final_v: Value =
            serde_json::from_str(&fs::read_to_string(tmp.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(final_v["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);

        install_codex(&tmp, "tokencrunch").unwrap();
        assert!(fs::read_to_string(tmp.join(".codex/config.toml"))
            .unwrap()
            .contains("[mcp_servers.tokencrunch]"));
        assert!(uninstall_codex(&tmp).unwrap());

        // Verify hot-install created a timestamped backup and supports project/local scopes
        let has_backup = fs::read_dir(tmp.join(".claude"))
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("settings.json.bak."));
        assert!(has_backup, "hot install must create a settings.json.bak.<ts> backup");

        let proj = tmp.join("repo");
        fs::create_dir_all(&proj).unwrap();
        install_claude_scoped(
            &tmp,
            &proj,
            ClaudeScope::Local,
            r"C:\Users\EYAL.DESKTOP-MJ2V5P0\tools\tokencrunch-1.1.0\bin\tokencrunch.exe",
        )
        .unwrap();
        let local_settings_raw =
            fs::read_to_string(proj.join(".claude/settings.local.json")).unwrap();
        let local_v: Value = serde_json::from_str(&local_settings_raw).unwrap();
        let cmd = local_v["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(
            cmd,
            "C:/Users/EYAL.DESKTOP-MJ2V5P0/tools/tokencrunch-1.1.0/bin/tokencrunch.exe claude-hook",
            "Windows hook command must use forward slashes so /usr/bin/bash never eats backslashes"
        );
        assert_eq!(
            format_hook_bin_cmd(r"\\?\C:\Program Files\tokencrunch\tokencrunch.exe"),
            "\"C:/Program Files/tokencrunch/tokencrunch.exe\""
        );
        assert!(uninstall_claude_path(&proj.join(".claude/settings.local.json")).unwrap());

        // Distill-only mode wires ONLY PreToolUse:Bash and removes any PostToolUse entry
        install_claude_with_mode(
            &tmp,
            &proj,
            ClaudeScope::Local,
            r"C:\tools\tokencrunch.exe",
            true,
        )
        .unwrap();
        let d_raw = fs::read_to_string(proj.join(".claude/settings.local.json")).unwrap();
        let d_val: Value = serde_json::from_str(&d_raw).unwrap();
        assert_eq!(d_val["hooks"]["PreToolUse"][0]["matcher"], "Bash");
        assert!(d_val["hooks"].get("PostToolUse").and_then(|v| v.as_array()).map(|a| a.is_empty()).unwrap_or(true));

        let _ = fs::remove_dir_all(&tmp);
    }
}
