use std::collections::BTreeSet;
use std::path::Path;

use ardia_state::ProfileId;
use ardia_state::persistence::session::LoadOptions;
use ardia_state::settings::{RETIRED_SETTING_KEYS, Settings};
use ardia_state::shortcuts::{Platform, Shortcut, default_sources};
use serde_json::{Map, Value};

use crate::plugins::defaults::{CONFIG_FILE, CONFIG_SETTING_KEYS, same_value};

const MAX_PROVIDERS: usize = 32;
const MAX_PROVIDER_ROWS: usize = 200;
const QUERY_SLOT: &str = "{query}";
const PROVIDER_ENTRY_KEYS: &[&str] = &["keyword", "title", "global", "rows", "url", "suggest"];
const ROW_KEYS: &[&str] = &["title", "url", "subtitle", "icon"];

use self::descriptions::DESCRIBED;

pub const EXCLUDED: &[&str] = &[
    "customSearchUrl",
    "newTabUrl",
    "customSearchEngines",
    "customSiteSearches",
    "extensionSearchEngines",
    "allowJavaScriptFromAppleEvents",
    "cliControl",
    "defaultProfileId",
    "engineMode",
    "pageEngine",
    "websiteEngines",
    "protectedVideoInWebKit",
    "offerWebKitForProtectedVideo",
    "engineSwitchKeepsPage",
    "engineSwitchAsksAboutUnsavedWork",
    "engineSwitchCarriesSiteData",
    "showCliPill",
    "webKitFraudWarnings",
];

#[derive(Debug, Default, PartialEq)]
pub struct ConfigSettings {
    pub values: Vec<(String, Value)>,
    pub problems: Vec<String>,
}

fn listed(words: &[String]) -> String {
    match words.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
    }
}

fn described(key: &str) -> &'static str {
    DESCRIBED
        .iter()
        .find(|(k, _)| *k == key)
        .map_or("has the wrong shape", |(_, d)| d)
}

pub fn read(
    doc: &Map<String, Value>,
    settings: &Settings,
    profiles: &[ProfileId],
) -> ConfigSettings {
    let Some(given) = doc.get("settings") else {
        return ConfigSettings::default();
    };
    let Some(given) = given.as_object() else {
        return ConfigSettings {
            values: Vec::new(),
            problems: vec![format!("{CONFIG_FILE}: settings must be an object")],
        };
    };
    checked(CONFIG_FILE, given, settings, profiles)
}

pub fn checked(
    label: &str,
    given: &Map<String, Value>,
    settings: &Settings,
    profiles: &[ProfileId],
) -> ConfigSettings {
    let mut out = ConfigSettings::default();
    for (key, value) in given {
        if EXCLUDED.contains(&key.as_str()) {
            out.problems
                .push(format!("{label}: {key} can't be set from a file"));
            continue;
        }
        if RETIRED_SETTING_KEYS.contains(&key.as_str()) {
            continue;
        }
        if !CONFIG_SETTING_KEYS.contains(&key.as_str()) {
            out.problems.push(format!("{label}: {key} isn't a setting"));
            continue;
        }
        if key == "shortcuts" {
            let current = serde_json::to_value(&settings.shortcuts)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            let (overrides, problems) = config_shortcuts(label, value, &current, profiles);
            out.problems.extend(problems);
            out.values.push((key.clone(), Value::Object(overrides)));
            continue;
        }
        if key == "omniboxProviders" {
            let (entries, problems) = provider_entries(value, "omniboxProviders");
            out.problems
                .extend(problems.into_iter().map(|p| format!("{label}: {p}")));
            out.values.push((key.clone(), Value::Array(entries)));
            continue;
        }
        let mut probe = settings.clone();
        if probe.set(key, value).is_err() {
            out.problems
                .push(format!("{label}: {key} {}", described(key)));
            continue;
        }
        if key == "launchActions"
            && let Some(entries) = value.as_array()
        {
            let bad: Vec<String> = entries
                .iter()
                .filter_map(Value::as_str)
                .filter_map(launch_action_problem)
                .collect();
            if !bad.is_empty() {
                out.problems
                    .push(format!("{label}: launchActions: {}", bad.join("; ")));
                continue;
            }
        }
        if key == "searchEngine" {
            let engines: Vec<String> = ardia_state::omnibox::engines::all_engines(
                &settings.custom_search_engines,
                &settings.extension_search_engines,
                &settings.custom_search_url,
            )
            .into_iter()
            .map(|e| e.id)
            .collect();
            if !value
                .as_str()
                .is_some_and(|v| engines.iter().any(|e| e == v))
            {
                out.problems.push(format!(
                    "{label}: searchEngine must name an existing engine ({})",
                    listed(&engines)
                ));
                continue;
            }
        }
        out.values.push((key.clone(), value.clone()));
    }
    keep_link_keys_apart(&mut out, settings);
    out
}

fn keep_link_keys_apart(out: &mut ConfigSettings, settings: &Settings) {
    let given = |key: &str| {
        out.values
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    };
    let (peek, split) = (given("peekModifier"), given("splitLinkModifier"));
    if peek.is_none() && split.is_none() {
        return;
    }
    let peek = peek.or_else(|| settings.get("peekModifier"));
    let split = split.or_else(|| settings.get("splitLinkModifier"));
    let alt = Some(Value::String("alt".into()));
    if peek != alt || split != alt {
        return;
    }
    out.problems.push(format!(
        "{CONFIG_FILE}: peekModifier and splitLinkModifier can't both be alt; Peek keeps alt and split view uses altShift"
    ));
    out.values
        .retain(|(k, _)| k != "peekModifier" && k != "splitLinkModifier");
    out.values
        .push(("peekModifier".into(), Value::String("alt".into())));
    out.values
        .push(("splitLinkModifier".into(), Value::String("altShift".into())));
}

pub fn changed(values: &[(String, Value)], settings: &Settings) -> Vec<(String, Value)> {
    values
        .iter()
        .filter(|(key, value)| settings.get(key).is_none_or(|now| !same_value(value, &now)))
        .cloned()
        .collect()
}

pub(crate) fn launch_action_problem(entry: &str) -> Option<String> {
    let (command, arg) = match entry.split_once(':') {
        Some((command, arg)) => (command, Some(arg)),
        None => (entry, None),
    };
    let Some(found) = crate::control_methods::catalog_command(command) else {
        return Some(format!("{command} isn't a command"));
    };
    if crate::control_methods::decision(found) != crate::control_methods::Decision::Run {
        return Some(format!("{command} can't run from launchActions"));
    }
    let variants: Vec<&str> = found.spec().variants.iter().map(|v| v.arg).collect();
    match arg {
        Some(arg) if !variants.contains(&arg) => Some(if variants.is_empty() {
            format!("{command} takes no argument")
        } else {
            format!("{command} takes one of: {}", variants.join(", "))
        }),
        _ => None,
    }
}

fn modifier_glyph(word: &str) -> Option<&'static str> {
    Some(match word {
        "cmd" | "command" => "⌘",
        "opt" | "option" | "alt" => "⌥",
        "ctrl" | "control" => "⌃",
        "shift" => "⇧",
        "fn" => "🌐",
        _ => return None,
    })
}

fn key_glyph(word: &str) -> Option<String> {
    let lower = word.to_lowercase();
    let named = match lower.as_str() {
        "space" => "Space",
        "tab" => "⇥",
        "return" => "↩",
        "escape" => "⎋",
        "delete" => "⌫",
        "up" => "↑",
        "down" => "↓",
        "left" => "←",
        "right" => "→",
        "home" => "↖",
        "end" => "↘",
        "pageup" => "⇞",
        "pagedown" => "⇟",
        _ => {
            let digits = lower.strip_prefix('f')?;
            let function = !digits.is_empty()
                && digits.len() <= 2
                && digits.chars().all(|c| c.is_ascii_digit());
            return function.then(|| lower.to_uppercase());
        }
    };
    Some(named.to_owned())
}

fn word_glyphs(text: &str) -> Option<String> {
    let (words, key) = text.rsplit_once('+')?;
    if key.is_empty() {
        return None;
    }
    let mut glyphs = String::new();
    for word in words.split('+') {
        glyphs.push_str(modifier_glyph(&word.to_lowercase())?);
    }
    glyphs.push_str(&key_glyph(key).unwrap_or_else(|| key.to_owned()));
    Some(glyphs)
}

pub fn parse_config_shortcut(text: &str) -> Option<Shortcut> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let glyphs = word_glyphs(trimmed)
        .or_else(|| key_glyph(trimmed))
        .unwrap_or_else(|| trimmed.to_owned());
    let chars: Vec<char> = glyphs.chars().collect();
    let modifiers = ['⌘', '⌥', '⌃', '⇧', '🌐'];
    let mut at = 0;
    while at + 1 < chars.len() && modifiers.contains(&chars[at]) {
        at += 1;
    }
    let name: String = chars[at..].iter().collect();
    if let Some(digits) = name.strip_prefix('F')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && !digits.parse::<u8>().is_ok_and(|n| (1..=20).contains(&n))
    {
        return None;
    }
    if name.chars().count() == 1 && modifiers.contains(&name.chars().next()?) {
        return None;
    }
    Shortcut::parse_glyphs(&glyphs)
}

fn per_profile(id: &str) -> Option<(&str, &str)> {
    let (command, profile) = id.split_once(':')?;
    let named = matches!(command, "switchProfile" | "newLittleArdia")
        && (1..=64).contains(&profile.len())
        && profile
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    named.then_some((command, profile))
}

type Overrides = Map<String, Value>;

pub fn config_shortcuts(
    file: &str,
    given: &Value,
    current: &Overrides,
    profiles: &[ProfileId],
) -> (Overrides, Vec<String>) {
    let Some(given) = given.as_object() else {
        return (
            current.clone(),
            vec![format!(
                "{file}: shortcuts must be an object of command id to shortcut"
            )],
        );
    };
    let platform = Platform::current();
    let statics = default_sources(platform, &[]);
    let known = default_sources(platform, profiles);
    let mut overrides = current.clone();
    let mut problems = Vec::new();
    for (id, value) in given {
        let defaults: Option<Vec<Shortcut>> = statics
            .iter()
            .find(|s| s.id == *id)
            .map(|s| s.keys.clone())
            .or_else(|| {
                per_profile(id).map(|_| {
                    known
                        .iter()
                        .find(|s| s.id == *id)
                        .map(|s| s.keys.clone())
                        .unwrap_or_default()
                })
            });
        let Some(defaults) = defaults else {
            problems.push(if id.starts_with("system:") {
                format!("{file}: shortcuts.{id} can't be rebound")
            } else {
                format!("{file}: shortcuts.{id} isn't a command")
            });
            continue;
        };
        let Some(text) = value.as_str() else {
            problems.push(format!(
                "{file}: shortcuts.{id} must be a string like \"cmd+shift+t\", \"⇧⌘T\" or \"\""
            ));
            continue;
        };
        if text.trim().is_empty() {
            overrides.insert(id.clone(), Value::Array(vec![Value::String(String::new())]));
            continue;
        }
        let Some(shortcut) = parse_config_shortcut(text) else {
            problems.push(format!(
                "{file}: shortcuts.{id} \"{text}\" isn't a shortcut (try \"cmd+shift+t\" or \"⇧⌘T\")"
            ));
            continue;
        };
        if defaults.contains(&shortcut) {
            overrides.remove(id);
        } else {
            overrides.insert(
                id.clone(),
                Value::Array(
                    shortcut
                        .to_stored()
                        .into_iter()
                        .map(Value::String)
                        .collect(),
                ),
            );
        }
    }
    (overrides, problems)
}

fn keyword_ok(value: &str) -> bool {
    (1..=32).contains(&value.chars().count())
        && !value
            .chars()
            .any(|c| c.is_whitespace() || "/?#:@.!".contains(c))
}

fn template_ok(template: &str) -> bool {
    template.contains(QUERY_SLOT)
        && ardia_state::omnibox::providers::provider_url(Some(&template.replace(QUERY_SLOT, "q")))
            .is_some()
}

fn remote_endpoint(template: &str) -> bool {
    if !template_ok(template) {
        return false;
    }
    let sample = template.replace(QUERY_SLOT, "q").to_lowercase();
    if sample.starts_with("https://") {
        return true;
    }
    ["127.0.0.1", "localhost", "[::1]"].iter().any(|host| {
        sample
            .strip_prefix("http://")
            .and_then(|rest| rest.strip_prefix(host))
            .is_some_and(|rest| {
                let rest = rest.strip_prefix(':').map_or(rest, |port| {
                    port.trim_start_matches(|c: char| c.is_ascii_digit())
                });
                rest.starts_with('/') || rest.starts_with('?')
            })
    })
}

fn checked_rows(rows: &Value, at: &str, problems: &mut Vec<String>) -> Option<Vec<Value>> {
    let Some(rows) = rows.as_array() else {
        problems.push(format!("{at}.rows must be a list of {{ title, url }} rows"));
        return None;
    };
    if rows.len() > MAX_PROVIDER_ROWS {
        problems.push(format!(
            "{at}.rows has more than {MAX_PROVIDER_ROWS} rows; the rest are skipped"
        ));
    }
    let mut kept = Vec::new();
    for (index, row) in rows.iter().take(MAX_PROVIDER_ROWS).enumerate() {
        let here = format!("{at}.rows[{index}]");
        let Some(fields) = row.as_object() else {
            problems.push(format!("{here} must be an object with title and url"));
            continue;
        };
        let unknown: Vec<&str> = fields
            .keys()
            .map(String::as_str)
            .filter(|k| !ROW_KEYS.contains(k))
            .collect();
        if !unknown.is_empty() {
            problems.push(format!(
                "{here}: {} isn't a row field (title, url, subtitle, icon)",
                unknown.join(", ")
            ));
            continue;
        }
        let text = |k: &str| fields.get(k).and_then(Value::as_str);
        if text("title").is_none_or(|t| t.trim().is_empty()) {
            problems.push(format!("{here}.title must be a string"));
            continue;
        }
        if ardia_state::omnibox::providers::provider_url(text("url")).is_none() {
            problems.push(format!("{here}.url must be an http or https URL"));
            continue;
        }
        if fields.get("subtitle").is_some_and(|s| !s.is_string()) {
            problems.push(format!("{here}.subtitle must be a string"));
            continue;
        }
        if fields.get("icon").is_some_and(|i| {
            !i.is_null() && ardia_state::omnibox::providers::provider_icon(i.as_str()).is_none()
        }) {
            problems.push(format!(
                "{here}.icon must be an https URL or a small data:image"
            ));
            continue;
        }
        kept.push(row.clone());
    }
    Some(kept)
}

fn checked_entry(value: &Value, at: &str) -> (Option<Value>, Vec<String>) {
    let mut problems = Vec::new();
    let fail = |problems: Vec<String>, problem: String| {
        let mut problems = problems;
        problems.push(format!("{at}{problem}"));
        (None, problems)
    };
    let Some(fields) = value.as_object() else {
        return fail(problems, " must be an object".into());
    };
    let unknown: Vec<&str> = fields
        .keys()
        .map(String::as_str)
        .filter(|k| !PROVIDER_ENTRY_KEYS.contains(k))
        .collect();
    if !unknown.is_empty() {
        return fail(
            problems,
            format!(
                ": {} isn't a provider field ({})",
                unknown.join(", "),
                PROVIDER_ENTRY_KEYS.join(", ")
            ),
        );
    }
    let keyword = fields.get("keyword");
    if keyword.is_some_and(|k| !k.as_str().is_some_and(keyword_ok)) {
        return fail(
            problems,
            ".keyword must be 1 to 32 characters without spaces or / ? # : @ . !".into(),
        );
    }
    let limit = ardia_state::omnibox::providers::PROVIDER_TITLE_LIMIT;
    if fields.get("title").is_some_and(|t| {
        !t.as_str()
            .is_some_and(|t| !t.trim().is_empty() && t.chars().count() <= limit)
    }) {
        return fail(
            problems,
            format!(".title must be a string of 1 to {limit} characters"),
        );
    }
    let global = fields.get("global");
    if global.is_some_and(|g| !g.is_boolean()) {
        return fail(problems, ".global must be true or false".into());
    }
    let is_global = global == Some(&Value::Bool(true));
    if is_global && keyword.is_some() {
        return fail(
            problems,
            ": a provider with a keyword shows only in its keyword mode; drop global or the keyword"
                .into(),
        );
    }
    let url = fields.get("url");
    if url.is_some_and(|u| !u.as_str().is_some_and(template_ok)) {
        return fail(
            problems,
            format!(".url must be an http or https URL containing {QUERY_SLOT}"),
        );
    }
    if url.is_some() && keyword.is_none() {
        return fail(
            problems,
            ".url needs a keyword: it turns what you type after the keyword into a link".into(),
        );
    }
    let suggest = fields.get("suggest");
    if suggest.is_some_and(|s| !s.as_str().is_some_and(remote_endpoint)) {
        return fail(
            problems,
            format!(".suggest must be an https URL containing {QUERY_SLOT}"),
        );
    }
    if suggest.is_some() && keyword.is_none() && !is_global {
        return fail(
            problems,
            ".suggest without a keyword needs global: true, since it sends everything you type to that server".into(),
        );
    }
    let rows = match fields.get("rows") {
        None => None,
        Some(rows) => match checked_rows(rows, at, &mut problems) {
            None => return (None, problems),
            Some(rows) => Some(rows),
        },
    };
    if rows.is_none() && url.is_none() && suggest.is_none() {
        return fail(problems, " needs rows, url or suggest".into());
    }
    if rows.as_ref().is_some_and(Vec::is_empty) && url.is_none() && suggest.is_none() {
        return (None, problems);
    }
    let mut entry = fields.clone();
    if let Some(rows) = rows {
        entry.insert("rows".into(), Value::Array(rows));
    }
    (Some(Value::Object(entry)), problems)
}

pub fn provider_entries(value: &Value, name: &str) -> (Vec<Value>, Vec<String>) {
    let Some(list) = value.as_array() else {
        return (
            Vec::new(),
            vec![format!("{name} must be a list of providers")],
        );
    };
    let mut entries = Vec::new();
    let mut problems = Vec::new();
    let mut keywords: BTreeSet<String> = BTreeSet::new();
    for (index, item) in list.iter().enumerate() {
        let at = format!("{name}[{index}]");
        if entries.len() >= MAX_PROVIDERS {
            problems.push(format!("{at}: at most {MAX_PROVIDERS} providers"));
            continue;
        }
        let (entry, found) = checked_entry(item, &at);
        problems.extend(found);
        let Some(entry) = entry else {
            continue;
        };
        let keyword = entry
            .get("keyword")
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        if let Some(keyword) = &keyword {
            if keywords.contains(keyword) {
                problems.push(format!(
                    "{at}.keyword “{keyword}” is already used by another provider"
                ));
                continue;
            }
            keywords.insert(keyword.clone());
        }
        entries.push(entry);
    }
    (entries, problems)
}

impl crate::coordinator::AppCoordinator {
    pub(crate) fn apply_config_settings(&self, values: &[(String, Value)]) {
        let settings = self.store().snapshot().settings.clone();
        let patch = changed(values, &settings);
        if patch.is_empty() {
            return;
        }
        ardia_telemetry::counts::count("config_settings_applies");
        let launch_actions = patch.iter().any(|(key, _)| key == "launchActions");
        if let Err(error) = self.dispatch_action(ardia_state::Action::UpdateSettings {
            patch: ardia_state::settings::SettingsPatch(patch),
            from_sync: false,
        }) {
            log::warn!("[config] config.json's settings weren't applied: {error}");
        }
        if launch_actions {
            self.check_approval_notices(true);
        }
    }
}

pub fn launch_load_options(config_dir: &Path) -> LoadOptions {
    let settings = crate::plugins::folders::config_file_settings(config_dir);
    let flag = |key: &str| settings.get(key).and_then(Value::as_bool);
    LoadOptions {
        restore_session: flag("restoreSession"),
        restore_tabs_unloaded: flag("restoreTabsUnloaded"),
        ..LoadOptions::default()
    }
}

mod descriptions;

#[cfg(test)]
mod tests;
