//! Offer symbols even in unfinished references. Scope effect labels to the
//! receiver's declaration and selected port.
use super::*;
use crate::context::symbol;

pub(super) fn names(items: &mut Items, source: &str, kinds: &[&str]) {
    for line in source
        .split(['\r', '\n'])
        .filter(|line| !line.starts_with(char::is_whitespace) && kinds.contains(&keyword(line)))
    {
        if let Some(name) = symbol(line) {
            items.add(format_address_name(&name), "Declared name");
        }
    }
}

pub(super) fn suggest(
    items: &mut Items,
    source: &str,
    _project: Option<&Project>,
    value: &str,
    key: &str,
) {
    let routes = key == "routes";
    let tap = key == "from";
    match key {
        "preset" => return names(items, source, &["@preset", "@kit"]),
        "clip" => return names(items, source, &["@clip"]),
        _ => {}
    }
    let segments: Vec<_> = split(value, '.').collect();
    let (partial, path) = segments.split_last().unwrap();
    let Some((root, rest)) = path.split_first() else {
        for (prefix, blocks) in [
            ("clip(", &["@clip"][..]),
            ("preset(", &["@preset", "@kit"][..]),
            ("bus(", &["@bus"][..]),
        ] {
            if partial.starts_with(prefix) {
                return names(items, source, blocks);
            }
        }
        if routes {
            items.list("master bus( clip(");
            names(items, source, &["@bus"]);
        } else if tap {
            items.list("clip(");
        } else {
            items.list("clip( preset( bus( master");
        }
        return;
    };
    if partial.starts_with("to(") {
        return names(items, source, &["@bus"]);
    }
    if matches!(rest.last(), Some(&"mix")) {
        items.list("vol pan to(");
        return;
    }
    if rest.last().is_some_and(|s| s.starts_with("fx")) {
        if routes {
            items.list("sidechain1");
        } else {
            parameters(items);
        }
        return;
    }
    let mut chain = (*root).to_string();
    let mut port = "out(main)";
    if root.starts_with("clip(") {
        let mut current = false;
        let mut sample = false;
        let mut preset = None;
        for raw in source.split(['\r', '\n']) {
            let line = raw.trim();
            if raw == raw.trim_start() && keyword(line) == "@clip" {
                current = symbol(line)
                    .is_some_and(|n| format!("clip({})", format_address_name(&n)) == *root);
            } else if line.starts_with('@') && BLOCKS.contains(&keyword(line)) {
                current = false;
            }
            if !current {
                continue;
            }
            if line.contains("sample:") {
                sample = true;
            }
            if let Some(entry) = line.strip_prefix("- ") {
                let mut entry_parts = split(head(entry), '.');
                let name = entry_parts.next().unwrap_or_default();
                if rest.is_empty() && entry_parts.next().is_none() {
                    items.add(name, "Instrument in this clip");
                }
                if rest.first() == Some(&name) {
                    if let Some(output) = entry_parts.next() {
                        items.add(format!("out({output})"), "Selected output");
                    }
                    if let Some(target) = split(entry, '|')
                        .nth(1)
                        .and_then(|s| split(s, ',').find_map(|p| p.trim().strip_prefix("preset:")))
                    {
                        preset = Some(target.trim());
                    }
                }
            }
        }
        if rest.is_empty() {
            if sample && !routes && !tap {
                items.list("mix");
            }
            return;
        }
        if rest.len() == 1 {
            items.list("out(main) out(out2)");
            if !routes && !tap {
                items.list("mix");
                parameters(items);
            }
            return;
        }
        if !rest[1].starts_with("out(") {
            return;
        }
        if !routes && !tap {
            items.list("mix");
        }
        chain = format!("preset({})", preset.unwrap_or_default());
        port = rest[1];
    } else if root.starts_with("preset(") {
        if rest.is_empty() {
            items.list("out(main) out(out2)");
            parameters(items);
            return;
        }
        port = rest[0];
    } else if *root == "master" {
        if !routes {
            items.list("vol");
        }
    } else {
        if !root.starts_with("bus(") {
            chain = format!("bus({root})");
        }
        if !routes {
            items.list("vol pan to(");
        }
    }
    if tap {
        return;
    }
    let mut active = false;
    let mut selected = false;
    let mut index = 0;
    for line in source.split(['\r', '\n']).map(str::trim) {
        if BLOCKS.contains(&keyword(line)) {
            let scope = match keyword(line) {
                "@master" => "master".into(),
                "@bus" => format!(
                    "bus({})",
                    symbol(line)
                        .map(|n| format_address_name(&n))
                        .unwrap_or_default()
                ),
                "@kit" | "@preset" => format!(
                    "preset({})",
                    symbol(line)
                        .map(|n| format_address_name(&n))
                        .unwrap_or_default()
                ),
                _ => String::new(),
            };
            active = scope == chain;
            selected = false;
        } else if active && line == "effects:" {
            selected = port == "out(main)";
        } else if active && line.starts_with("out(") {
            // Effect groups use out(2), addresses use out(out2).
            let selector = line
                .strip_prefix("out(")
                .and_then(|value| value.strip_suffix("):"));
            selected = match selector.and_then(|n| n.parse::<u32>().ok()) {
                Some(index) => format!("out(out{index})") == port,
                None => line.trim_end_matches(':') == port,
            };
        } else if active
            && selected
            && let Some(effect) = line.strip_prefix("- ")
        {
            index += 1;
            items.add(format!("fx{index}"), "Effect by position");
            if let Some((label, _)) = effect.split_once('|') {
                let label = label.trim();
                items.add(
                    if partial.starts_with("fx(") {
                        label.to_owned()
                    } else {
                        format!("fx({label})")
                    },
                    "Effect by label",
                );
            }
        }
    }
}
fn parameters(items: &mut Items) {
    items.add("filter.cutoff", "Built-in parameter path");
    items.add("\"Label\"#41", "Hosted parameter by native ID");
}
