//! Converts Adblock Plus / EasyList / uBlock network filters into WebKit
//! content-blocker JSON, which WebKit compiles to bytecode and runs natively.
//!
//! Supported: `||host^` and plain patterns with `*`, `^`, `|` anchors;
//! `@@` exceptions; options third-party/first-party, resource types, popup,
//! document/doc/all, domain=, match-case. Cosmetic (`##`) rules, regex rules
//! and options WebKit can't express (redirect=, csp=, removeparam, ...) are
//! skipped rather than approximated.
//!
//! `convert_dnr` turns the same lists into declarativeNetRequest rules.

use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// WebKit refuses lists above ~150k rules; stay well below.
const MAX_RULES: usize = 120_000;

/// Every resource type except top-level documents and popups.
const SUBRESOURCES: &[&str] =
    &["image", "style-sheet", "script", "font", "raw", "svg-document", "media", "ping", "websocket", "other"];

pub struct Converted {
    pub json: String,
    pub rules: usize,
    pub skipped: usize,
}

pub fn convert(text: &str) -> Converted {
    let mut blocks = Vec::new();
    let mut allows = Vec::new();
    let mut skipped = 0;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('!') || line.starts_with('[') {
            continue;
        }
        if line.contains("##") || line.contains("#@#") || line.contains("#?#") || line.contains("#$#") || line.contains("#%#") {
            continue; // cosmetic
        }
        match convert_rule(line) {
            Some((rule, true)) => allows.push(rule),
            Some((rule, false)) => blocks.push(rule),
            None => skipped += 1,
        }
    }
    blocks.truncate(MAX_RULES.saturating_sub(allows.len()));
    let rules = blocks.len() + allows.len();
    // Exceptions only override rules that come before them.
    blocks.extend(allows);
    Converted { json: Json::Array(blocks).to_string(), rules, skipped }
}

/// `convert`, with the result kept in `dir` as `<base>.json`. Returns the
/// name it's compiled under, which changes with what's in it. Slow for a big
/// list: not for the UI thread.
pub fn convert_to_cache(text: &str, dir: &Path, base: &str) -> (String, Converted) {
    let converted = convert(text);
    let ident = format!("{base}-{:016x}", crate::plugins::hash(&converted.json));
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(dir.join(format!("{base}.json")), &converted.json);
    (ident, converted)
}

/// Returns (rule, is_exception).
fn convert_rule(line: &str) -> Option<(Json, bool)> {
    let (exception, line) = match line.strip_prefix("@@") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let (pattern, options) = split_options(line);
    if pattern.len() > 1 && pattern.starts_with('/') && pattern.ends_with('/') {
        return None; // regex rule
    }
    if !pattern.is_ascii() {
        return None;
    }

    let mut types: Vec<&str> = Vec::new();
    let mut load_type: Option<&str> = None;
    let mut if_domains: Vec<String> = Vec::new();
    let mut unless_domains: Vec<String> = Vec::new();
    let mut case_sensitive = false;
    let mut subframe_only = false;
    let mut all = false;

    for opt in options.split(',').filter(|o| !o.is_empty()) {
        match opt {
            "third-party" | "3p" => load_type = Some("third-party"),
            "~third-party" | "~3p" | "first-party" | "1p" => load_type = Some("first-party"),
            "match-case" => case_sensitive = true,
            "important" => {}
            "all" => all = true,
            "script" => types.push("script"),
            "image" => types.push("image"),
            "stylesheet" | "css" => types.push("style-sheet"),
            "font" => types.push("font"),
            "media" => types.push("media"),
            "xmlhttprequest" | "xhr" => types.push("raw"),
            "websocket" => types.push("websocket"),
            "ping" | "beacon" => types.push("ping"),
            "other" | "object" => types.push("other"),
            "popup" | "popunder" => types.push("popup"),
            "document" | "doc" if !exception => types.push("document"),
            "subdocument" | "frame" => subframe_only = true,
            _ => {
                {
                    let list = opt.strip_prefix("domain=")?;
                    for d in list.split('|') {
                        let (neg, d) = match d.strip_prefix('~') {
                            Some(rest) => (true, rest),
                            None => (false, d),
                        };
                        if d.is_empty() || !d.is_ascii() || d.contains('*') {
                            return None;
                        }
                        let d = format!("*{}", d.to_ascii_lowercase());
                        if neg { unless_domains.push(d) } else { if_domains.push(d) }
                    }
                }
            }
        }
    }

    let (url_filter, host_anchored) = pattern_to_regex(pattern)?;

    let mut trigger = json!({ "url-filter": url_filter });
    if case_sensitive {
        trigger["url-filter-is-case-sensitive"] = json!(true);
    }
    if subframe_only {
        if !types.is_empty() {
            return None; // can't combine frame-only with other types in one rule
        }
        types.push("document");
        trigger["load-context"] = json!(["child-frame"]);
    }
    if all {
        types.clear();
    } else if types.is_empty() && !host_anchored && !exception {
        // A typeless `||host^` block also stops top-level visits and redirects
        // to that host. Other typeless patterns stick to subresources so they
        // can't block the page you actually asked for.
        types.extend_from_slice(SUBRESOURCES);
    }
    if !types.is_empty() {
        types.sort_unstable();
        types.dedup();
        trigger["resource-type"] = json!(types);
    }
    if let Some(lt) = load_type {
        trigger["load-type"] = json!([lt]);
    }
    // WebKit allows if-domain or unless-domain, not both.
    if !if_domains.is_empty() {
        trigger["if-domain"] = json!(if_domains);
    } else if !unless_domains.is_empty() {
        trigger["unless-domain"] = json!(unless_domains);
    }
    let action = if exception { "ignore-previous-rules" } else { "block" };
    Some((json!({ "trigger": trigger, "action": { "type": action } }), exception))
}

/// Split `pattern$options`, only treating `$` as a separator when what
/// follows looks like an option list.
fn split_options(line: &str) -> (&str, &str) {
    if let Some(pos) = line.rfind('$') {
        let opts = &line[pos + 1..];
        let looks_like_options = !opts.is_empty()
            && opts.chars().all(|c| c.is_ascii_alphanumeric() || "~,=|._-*".contains(c));
        if looks_like_options {
            return (&line[..pos], opts);
        }
    }
    (line, "")
}

/// ABP pattern -> WebKit url-filter regex. Returns (regex, is `||host` rule).
fn pattern_to_regex(pattern: &str) -> Option<(String, bool)> {
    let mut out = String::new();
    let mut rest = pattern;
    let mut host_anchored = false;

    if let Some(r) = rest.strip_prefix("||") {
        out.push_str("^[^:]+://+([^:/]+\\.)?");
        rest = r;
        host_anchored = true;
        // `||host^` -> the host must end right there.
        let host_end = rest.find(['^', '/', '*', ':', '?']).unwrap_or(rest.len());
        let (host, tail) = rest.split_at(host_end);
        if host.is_empty() {
            return None;
        }
        out.push_str(&escape(&host.to_ascii_lowercase()));
        rest = match tail.strip_prefix('^') {
            Some(t) => {
                out.push_str("[/:]");
                t
            }
            None => tail,
        };
    } else if let Some(r) = rest.strip_prefix('|') {
        out.push('^');
        rest = r;
    }

    let (body, end_anchor) = match rest.strip_suffix('|') {
        Some(b) => (b, true),
        None => (rest, false),
    };
    if body.contains('|') {
        return None;
    }
    let chars: Vec<char> = body.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        match c {
            '*' => out.push_str(".*"),
            // A trailing `^` also matches end-of-URL; dropping it is the
            // closest WebKit-compatible approximation.
            '^' if i + 1 == chars.len() => {}
            '^' => out.push_str("[/:?&=]"),
            c => out.push_str(&escape(&c.to_string())),
        }
    }
    if end_anchor {
        out.push('$');
    }
    let trimmed = out.trim_start_matches(".*").trim_end_matches(".*");
    let out = if trimmed.is_empty() { ".*".to_string() } else { trimmed.to_string() };
    Some((out, host_anchored))
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+?()[]{}$^|".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The same lists as declarativeNetRequest rules, for engines that take
/// those (GeckoView's WebExtensions): the ABP pattern is DNR's own
/// `urlFilter` syntax, so rules carry over as they are. What DNR can't
/// express (regex rules, popup-only rules, the options above) is skipped,
/// as for WebKit. Ids start at `first_id`.
pub struct ConvertedDnr {
    pub rules: Vec<Json>,
    pub skipped: usize,
}

/// Every resource type, top-level pages included: a typeless `||host^`
/// block keeps you off that host, as with WebKit.
const DNR_ALL: &[&str] = &[
    "main_frame", "sub_frame", "stylesheet", "script", "image", "font", "object", "xmlhttprequest", "ping",
    "media", "websocket", "other",
];

pub fn convert_dnr(text: &str, first_id: u64) -> ConvertedDnr {
    let mut rules = Vec::new();
    let mut skipped = 0;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('!') || line.starts_with('[') {
            continue;
        }
        if line.contains("##") || line.contains("#@#") || line.contains("#?#") || line.contains("#$#") || line.contains("#%#") {
            continue; // cosmetic
        }
        match dnr_rule(line) {
            Some(mut rule) => {
                rule["id"] = json!(first_id + rules.len() as u64);
                rules.push(rule);
            }
            None => skipped += 1,
        }
    }
    rules.truncate(MAX_RULES);
    ConvertedDnr { rules, skipped }
}

fn dnr_rule(line: &str) -> Option<Json> {
    let (exception, line) = match line.strip_prefix("@@") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let (pattern, options) = split_options(line);
    if pattern.len() > 1 && pattern.starts_with('/') && pattern.ends_with('/') {
        return None; // regex rule
    }
    if !pattern.is_ascii() || pattern.is_empty() || pattern.starts_with("||*") {
        return None;
    }
    let body = pattern.strip_prefix("||").or_else(|| pattern.strip_prefix('|')).unwrap_or(pattern);
    let body = body.strip_suffix('|').unwrap_or(body);
    if body.contains('|') || body.is_empty() || body.chars().all(|c| c == '*') {
        return None;
    }
    let host_anchored = pattern.starts_with("||");

    let mut types: Vec<&str> = Vec::new();
    let mut domain_type: Option<&str> = None;
    let mut initiators: Vec<String> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();
    let mut case_sensitive = false;
    let mut important = false;
    let mut all = false;
    let mut popup_only = false;
    for opt in options.split(',').filter(|o| !o.is_empty()) {
        match opt {
            "third-party" | "3p" => domain_type = Some("thirdParty"),
            "~third-party" | "~3p" | "first-party" | "1p" => domain_type = Some("firstParty"),
            "match-case" => case_sensitive = true,
            "important" => important = true,
            "all" => all = true,
            "script" => types.push("script"),
            "image" => types.push("image"),
            "stylesheet" | "css" => types.push("stylesheet"),
            "font" => types.push("font"),
            "media" => types.push("media"),
            "xmlhttprequest" | "xhr" => types.push("xmlhttprequest"),
            "websocket" => types.push("websocket"),
            "ping" | "beacon" => types.push("ping"),
            "object" => types.push("object"),
            "other" => types.push("other"),
            "popup" | "popunder" => popup_only = true,
            "document" | "doc" if !exception => types.push("main_frame"),
            "subdocument" | "frame" => types.push("sub_frame"),
            _ => {
                let list = opt.strip_prefix("domain=")?;
                for d in list.split('|') {
                    let (neg, d) = match d.strip_prefix('~') {
                        Some(rest) => (true, rest),
                        None => (false, d),
                    };
                    if d.is_empty() || !d.is_ascii() || d.contains('*') {
                        return None;
                    }
                    let d = d.to_ascii_lowercase();
                    if neg { excluded.push(d) } else { initiators.push(d) }
                }
            }
        }
    }
    // DNR has no pop-up type: a rule only for pop-ups is left to the
    // browser's own pop-up blocking.
    if popup_only && types.is_empty() && !all {
        return None;
    }
    if all || (types.is_empty() && (host_anchored || exception)) {
        types = DNR_ALL.to_vec();
    }
    let mut condition = json!({ "urlFilter": pattern.to_ascii_lowercase_unless(case_sensitive) });
    if case_sensitive {
        condition["isUrlFilterCaseSensitive"] = json!(true);
    }
    if !types.is_empty() {
        types.sort_unstable();
        types.dedup();
        condition["resourceTypes"] = json!(types);
    }
    if let Some(dt) = domain_type {
        condition["domainType"] = json!(dt);
    }
    if !initiators.is_empty() {
        condition["initiatorDomains"] = json!(initiators);
    }
    if !excluded.is_empty() {
        condition["excludedInitiatorDomains"] = json!(excluded);
    }
    let (action, priority) = match (exception, important) {
        (true, _) => ("allow", 2),
        (false, true) => ("block", 3),
        (false, false) => ("block", 1),
    };
    Some(json!({ "priority": priority, "action": { "type": action }, "condition": condition }))
}

trait LowerUnless {
    fn to_ascii_lowercase_unless(&self, keep: bool) -> String;
}

impl LowerUnless for str {
    fn to_ascii_lowercase_unless(&self, keep: bool) -> String {
        if keep { self.to_string() } else { self.to_ascii_lowercase() }
    }
}

/// How many patterns go into one regex: more share more of their start, but
/// an engine refuses a regex past some size.
const PATTERNS_PER_REGEX: usize = 500;

/// The same rules in far fewer. Gecko checks every rule against every
/// request, one after the other, in JavaScript, on the browser's main
/// thread: the lists' 118,000 took 60 ms a request on a fast desktop. But a
/// rule's `requestDomains` are looked up in a set however many there are,
/// and a regex tries patterns that start alike together. So rules alike but
/// for their pattern become one with all the hosts (`||host^`), and a few
/// with the other patterns as a regex. Each request is still answered the
/// same. Ids start at `first_id`.
pub fn compact_dnr(rules: Vec<Json>, first_id: u64) -> Vec<Json> {
    #[derive(Default)]
    struct Alike {
        rule: Json,
        hosts: BTreeSet<String>,
        /// Anchored to a host's start (`||`), and the others.
        patterns: [BTreeSet<String>; 2],
    }
    let mut groups: BTreeMap<String, Alike> = BTreeMap::new();
    let mut out = Vec::new();
    for mut rule in rules {
        let original = rule.clone();
        let Some(o) = rule.as_object_mut() else { continue };
        o.remove("id");
        let Some(c) = o.get_mut("condition").and_then(Json::as_object_mut) else { continue };
        let filter = c.remove("urlFilter").and_then(|f| f.as_str().map(str::to_string));
        let domains = c.remove("requestDomains");
        if c.contains_key("regexFilter") || (filter.is_some() && domains.is_some()) || (filter.is_none() && domains.is_none()) {
            out.push(original);
            continue;
        }
        let host = filter.as_deref().and_then(only_host).map(str::to_string);
        if host.is_some() {
            // A host has no upper and lower case.
            c.remove("isUrlFilterCaseSensitive");
        }
        let group = groups.entry(rule.to_string()).or_insert_with(|| Alike { rule, ..Alike::default() });
        match (host, filter) {
            (Some(h), _) => _ = group.hosts.insert(h),
            (None, Some(f)) => _ = group.patterns[usize::from(!f.starts_with("||"))].insert(f),
            (None, None) => group.hosts.extend(domains.iter().flat_map(|d| d.as_array()).flatten().filter_map(|d| d.as_str().map(str::to_string))),
        }
    }
    for g in groups.into_values() {
        if !g.hosts.is_empty() {
            let mut rule = g.rule.clone();
            rule["condition"]["requestDomains"] = json!(g.hosts);
            out.push(rule);
        }
        for patterns in g.patterns {
            let patterns: Vec<String> = patterns.into_iter().collect();
            for some in patterns.chunks(PATTERNS_PER_REGEX) {
                let mut rule = g.rule.clone();
                match some {
                    [one] => rule["condition"]["urlFilter"] = json!(one),
                    _ => rule["condition"]["regexFilter"] = json!(patterns_to_regex(some)),
                }
                out.push(rule);
            }
        }
    }
    for (i, rule) in out.iter_mut().enumerate() {
        rule["id"] = json!(first_id + i as u64);
    }
    out
}

/// The host of a pattern that's nothing else (`||host^`). Gecko throws out
/// a rule, all its hosts with it, for one that's not as it would write it:
/// any it might not (numbers that aren't a whole IP address, punycode) stay
/// patterns.
fn only_host(pattern: &str) -> Option<&str> {
    let host = pattern.strip_prefix("||")?.strip_suffix('^')?;
    let label = |l: &str| {
        (1..=63).contains(&l.len()) && !l.starts_with("xn--") && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    let named = host.rsplit('.').next().is_some_and(|l| l.starts_with(|c: char| c.is_ascii_lowercase()));
    let address = host.parse::<std::net::Ipv4Addr>().is_ok();
    (host.len() <= 253 && host.split('.').all(label) && (named || address)).then_some(host)
}

/// `urlFilter` patterns, all of them `||` or none, as one regex.
fn patterns_to_regex(patterns: &[String]) -> String {
    /// What can come next, and whether a pattern ends here.
    #[derive(Default)]
    struct Next {
        end: bool,
        then: BTreeMap<String, Next>,
    }
    impl Next {
        fn write(&self, out: &mut String) {
            // Whatever follows a pattern's end matches already.
            if self.end || self.then.is_empty() {
                return;
            }
            let several = self.then.len() > 1;
            if several {
                out.push_str("(?:");
            }
            for (i, (piece, next)) in self.then.iter().enumerate() {
                if i > 0 {
                    out.push('|');
                }
                out.push_str(piece);
                next.write(out);
            }
            if several {
                out.push(')');
            }
        }
    }
    let mut first = Next::default();
    for pattern in patterns {
        let mut at = &mut first;
        for piece in pattern_pieces(pattern) {
            at = at.then.entry(piece).or_default();
        }
        at.end = true;
    }
    // Where a host, or a part of it, starts.
    let mut out = String::from(if patterns[0].starts_with("||") { "^[a-z]+://(?:[^/]*[.@])?" } else { "" });
    first.write(&mut out);
    out
}

/// A `urlFilter` pattern (without its `||`), piece by piece as regexes.
fn pattern_pieces(pattern: &str) -> Vec<String> {
    let mut rest = pattern.strip_prefix("||").unwrap_or(pattern);
    let mut pieces = Vec::new();
    if let Some(r) = rest.strip_prefix('|') {
        rest = r;
        if !rest.starts_with('*') {
            pieces.push("^".to_string());
        }
    }
    let mut end = false;
    if let Some(r) = rest.strip_suffix('|') {
        rest = r;
        end = !rest.ends_with('*');
    }
    // At either end `*` says nothing.
    let rest = rest.trim_matches('*');
    let last = rest.len().saturating_sub(1);
    for (i, c) in rest.char_indices() {
        match c {
            '*' if pieces.last().is_some_and(|p| p == ".*") => {}
            '*' => pieces.push(".*".to_string()),
            // A separator, or the address's end.
            '^' if i == last => pieces.push("(?:[^A-Za-z0-9_.%-]|$)".to_string()),
            '^' => pieces.push("[^A-Za-z0-9_.%-]".to_string()),
            c if c.is_ascii_alphanumeric() || "/_-&=:;,%~!@#'\"<> ".contains(c) => pieces.push(c.to_string()),
            c => pieces.push(format!("\\{c}")),
        }
    }
    if end {
        pieces.push("$".to_string());
    }
    pieces
}

/// WebKit content-blocker rules (a plugin's own `blocklists`) as DNR rules:
/// `||host^`-style patterns become `requestDomains`, other patterns a
/// `regexFilter`. Only "block" rules carry over.
pub fn webkit_to_dnr(rules: &Json, first_id: u64) -> Vec<Json> {
    const HOST_START: &str = "^[^:]+://+([^:/]+\\.)?";
    let mut out = Vec::new();
    for rule in rules.as_array().into_iter().flatten() {
        if rule["action"]["type"] != "block" {
            continue;
        }
        let Some(filter) = rule["trigger"]["url-filter"].as_str() else { continue };
        let host = filter
            .strip_prefix(HOST_START)
            .and_then(|r| r.strip_suffix("[:/]"))
            .map(|h| h.replace("\\.", "."))
            .filter(|h| h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'));
        let mut condition = match host {
            Some(h) => json!({ "requestDomains": [h] }),
            None => json!({ "regexFilter": filter }),
        };
        if let Some(lt) = rule["trigger"]["load-type"].as_array().and_then(|a| a.first()).and_then(Json::as_str) {
            condition["domainType"] = json!(if lt == "third-party" { "thirdParty" } else { "firstParty" });
        }
        if let Some(types) = rule["trigger"]["resource-type"].as_array() {
            let map = |t: &str| match t {
                "document" => Some("main_frame"),
                "image" => Some("image"),
                "style-sheet" => Some("stylesheet"),
                "script" => Some("script"),
                "font" => Some("font"),
                "raw" => Some("xmlhttprequest"),
                "media" => Some("media"),
                "ping" => Some("ping"),
                "websocket" => Some("websocket"),
                "svg-document" | "other" => Some("other"),
                _ => None,
            };
            let mut t: Vec<&str> = types.iter().filter_map(Json::as_str).filter_map(map).collect();
            t.sort_unstable();
            t.dedup();
            if t.is_empty() {
                continue;
            }
            condition["resourceTypes"] = json!(t);
        }
        out.push(json!({ "id": first_id + out.len() as u64, "priority": 1, "action": { "type": "block" }, "condition": condition }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(rule: &str) -> Json {
        convert_rule(rule).map(|(r, _)| r).unwrap_or(Json::Null)
    }

    #[test]
    fn a_converted_list_is_kept_under_a_name_of_its_own() {
        let dir = std::env::temp_dir().join(format!("wisp-adblock-test-{}", std::process::id()));
        let (first, list) = convert_to_cache("||ads.example^\n", &dir, "adblock-easylist");
        assert_eq!(list.rules, 1);
        assert_eq!(std::fs::read_to_string(dir.join("adblock-easylist.json")).unwrap(), list.json);
        assert!(first.starts_with("adblock-easylist-"));
        assert_eq!(convert_to_cache("||ads.example^\n", &dir, "adblock-easylist").0, first);
        assert_ne!(convert_to_cache("||other.example^\n", &dir, "adblock-easylist").0, first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_rules_block_everything_including_redirects() {
        let r = one("||ads.example.com^");
        assert_eq!(r["trigger"]["url-filter"], "^[^:]+://+([^:/]+\\.)?ads\\.example\\.com[/:]");
        assert!(r["trigger"].get("resource-type").is_none());
        assert_eq!(r["action"]["type"], "block");
    }

    #[test]
    fn options() {
        let r = one("||t.com^$third-party,script,domain=a.com|b.org");
        assert_eq!(r["trigger"]["load-type"], json!(["third-party"]));
        assert_eq!(r["trigger"]["resource-type"], json!(["script"]));
        assert_eq!(r["trigger"]["if-domain"], json!(["*a.com", "*b.org"]));
        assert_eq!(one("||p.com^$popup")["trigger"]["resource-type"], json!(["popup"]));
        assert_eq!(one("||f.com^$subdocument")["trigger"]["load-context"], json!(["child-frame"]));
        assert!(one("||x.com^$redirect=noop.js").is_null());
        assert!(one("/banner[0-9]+/").is_null());
    }

    #[test]
    fn generic_patterns_skip_top_level_documents() {
        let r = one("/ads/banner*.gif");
        assert_eq!(r["trigger"]["url-filter"], "/ads/banner.*\\.gif");
        let types = r["trigger"]["resource-type"].as_array().unwrap();
        assert!(!types.contains(&json!("document")));
    }

    #[test]
    fn exceptions_come_last() {
        let c = convert("@@||good.com^\n||bad.com^\nexample.com##.ad\n! comment");
        let rules: Json = serde_json::from_str(&c.json).unwrap();
        assert_eq!(c.rules, 2);
        assert_eq!(rules[0]["action"]["type"], "block");
        assert_eq!(rules[1]["action"]["type"], "ignore-previous-rules");
    }

    #[test]
    fn dnr_rules_merge() {
        let text = "||ads.com^\n||b.net^\n||9.9.9.9^\n||1.2.3^\n||xn--a.com^\n||b.net^$script\n||c.org/ad^\n||c.org/ad^x\n||c.org/b*.js|\n@@||ads.com^$domain=x.com\n";
        let rules = compact_dnr(convert_dnr(text, 1).rules, 1);
        let ids: Vec<u64> = rules.iter().filter_map(|r| r["id"].as_u64()).collect();
        assert_eq!(ids, (1..=rules.len() as u64).collect::<Vec<_>>());
        assert_eq!(rules.len(), 4, "{rules:?}");
        let all = rules.iter().find(|r| r["condition"]["requestDomains"].as_array().is_some_and(|d| d.len() > 1)).unwrap();
        // Hosts Gecko might write otherwise would cost the rule: patterns.
        assert_eq!(all["condition"]["requestDomains"], json!(["9.9.9.9", "ads.com", "b.net"]));
        let patterns = rules.iter().find_map(|r| r["condition"]["regexFilter"].as_str()).unwrap();
        let re = regex::RegexBuilder::new(patterns).case_insensitive(true).build().unwrap();
        for yes in ["https://c.org/ad", "https://www.c.org/AD/x", "https://c.org/ad?x", "http://c.org/b1.js", "https://xn--a.com/", "https://u@c.org:80/ad", "https://1.2.3/"] {
            assert_eq!(re.is_match(yes), yes != "https://u@c.org:80/ad", "{yes}");
        }
        for no in ["https://c.org/adx", "https://notc.org/ad", "https://c.org/b1.jsx", "https://d.com/c.org/ad", "https://1.2.3.4/"] {
            assert!(!re.is_match(no), "{no}");
        }
    }

    #[test]
    fn dnr_patterns_as_regexes() {
        let re = |p: &[&str]| patterns_to_regex(&p.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        assert_eq!(re(&["/ads/a.", "/ads/b", "/ads/bcd"]), "/ads/(?:a\\.|b)");
        assert_eq!(re(&["|https://a*", "*x**y|"]), "(?:^https://a|x.*y$)");
    }

    #[test]
    fn dnr_rules() {
        let c = convert_dnr("! comment\n||ads.example.com^\n@@||ads.example.com/ok^$script\n/banner/*$image,third-party,domain=a.com|~b.a.com\n##.ad\n/re[a-z]/\n||x.com^$popup\n||Y.com/Path$match-case\n", 1);
        assert_eq!(c.rules.len(), 4, "{:?}", c.rules);
        assert_eq!(c.skipped, 2);
        let r = &c.rules;
        assert_eq!(r[0]["id"], 1);
        assert_eq!(r[0]["condition"]["urlFilter"], "||ads.example.com^");
        assert!(r[0]["condition"]["resourceTypes"].as_array().unwrap().iter().any(|t| t == "main_frame"));
        assert_eq!(r[1]["action"]["type"], "allow");
        assert_eq!(r[1]["condition"]["resourceTypes"], json!(["script"]));
        assert_eq!(r[2]["condition"]["domainType"], "thirdParty");
        assert_eq!(r[2]["condition"]["initiatorDomains"], json!(["a.com"]));
        assert_eq!(r[2]["condition"]["excludedInitiatorDomains"], json!(["b.a.com"]));
        assert_eq!(r[3]["condition"]["urlFilter"], "||Y.com/Path");
        assert_eq!(r[3]["condition"]["isUrlFilterCaseSensitive"], true);
    }

    #[test]
    fn webkit_rules_to_dnr() {
        let wk = json!([
            { "trigger": { "url-filter": "^[^:]+://+([^:/]+\\.)?google-analytics\\.com[:/]", "load-type": ["third-party"] }, "action": { "type": "block" } },
            { "trigger": { "url-filter": "/ads/[0-9]+", "resource-type": ["image", "raw"] }, "action": { "type": "block" } },
            { "trigger": { "url-filter": "x" }, "action": { "type": "ignore-previous-rules" } }
        ]);
        let d = webkit_to_dnr(&wk, 10);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0]["id"], 10);
        assert_eq!(d[0]["condition"]["requestDomains"], json!(["google-analytics.com"]));
        assert_eq!(d[0]["condition"]["domainType"], "thirdParty");
        assert_eq!(d[1]["condition"]["regexFilter"], "/ads/[0-9]+");
        assert_eq!(d[1]["condition"]["resourceTypes"], json!(["image", "xmlhttprequest"]));
    }
}
