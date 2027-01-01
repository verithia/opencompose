//! Plugin identifier normalization and lookup: exact forms win, normalized
//! and bundle-identifier forms resolve only when unambiguous.

use std::path::{Path, PathBuf};

use super::{PluginCategory, PluginFormat, PluginInfo};

/// The identifier forms derived once per lookup.
pub(super) struct PluginQuery {
    raw: String,
    normalized: String,
    path: Option<PathBuf>,
    canonical_path: Option<PathBuf>,
    bundle_identifier: Option<String>,
    vst3_class: Option<crate::plugin_identity::Vst3ClassSelector>,
}

impl PluginQuery {
    pub(super) fn parse(identifier: &str) -> Option<Self> {
        let raw = identifier.trim();
        let normalized = identifier_key(raw);
        if raw.is_empty() || normalized.is_empty() {
            return None;
        }
        let bundle = crate::vst2::shell::parse(raw)
            .and_then(|(_, path)| path)
            .unwrap_or(raw);
        let path = (bundle.contains('/') || bundle.contains('\\')).then(|| PathBuf::from(bundle));
        let canonical_path = path
            .as_deref()
            .and_then(|path| std::fs::canonicalize(path).ok());
        // CFBundleIdentifier is reverse-DNS, so a dot is required.
        let bundle_identifier = (raw.contains('.') && !raw.contains('/') && !raw.contains('\\'))
            .then(|| normalized_bundle_identifier(raw));
        Some(Self {
            raw: raw.to_string(),
            normalized,
            path,
            canonical_path,
            bundle_identifier,
            vst3_class: crate::parse_vst3_class_selector(raw),
        })
    }

    pub(super) fn raw(&self) -> &str {
        &self.raw
    }

    pub(super) fn is_explicit_path(&self) -> bool {
        self.path.is_some()
    }

    /// An existing path whose extension matches the requested format.
    pub(super) fn direct_bundle_path(&self, format: PluginFormat) -> Option<&Path> {
        let path = self.path.as_deref()?;
        let extension = path.extension()?.to_str()?;
        let supported = match format {
            PluginFormat::Vst3 => extension.eq_ignore_ascii_case("vst3"),
            PluginFormat::Clap => extension.eq_ignore_ascii_case("clap"),
            PluginFormat::Au => extension.eq_ignore_ascii_case("component"),
            PluginFormat::Lv2 => extension.eq_ignore_ascii_case("lv2"),
            PluginFormat::Vst2 => ["vst", "so", "dll"]
                .iter()
                .any(|expected| extension.eq_ignore_ascii_case(expected)),
            PluginFormat::Internal => return None,
        };
        (supported && path.exists()).then_some(path)
    }
}

/// Resolve a query against an inventory, preferring exact identifiers.
pub(super) fn resolve_plugin<'a>(
    plugins: &'a [PluginInfo],
    query: &PluginQuery,
    format: PluginFormat,
) -> Option<&'a PluginInfo> {
    resolve_candidates(
        plugins.iter().filter(|plugin| plugin.format == format),
        query,
    )
}

pub(super) fn resolve_candidates<'a>(
    candidates: impl Iterator<Item = &'a PluginInfo> + Clone,
    query: &PluginQuery,
) -> Option<&'a PluginInfo> {
    if candidates
        .clone()
        .next()
        .is_some_and(|plugin| plugin.format == PluginFormat::Vst3)
    {
        return resolve_vst3(candidates, query).ok().flatten();
    }
    if candidates.clone().next()?.format == PluginFormat::Vst2 {
        use crate::vst2::shell;
        if query.raw.starts_with(shell::PREFIX) {
            let (id, path) = shell::parse(&query.raw)?;
            return same_installation(candidates.filter(|plugin| {
                shell::parse(&plugin.id).is_some_and(|(other, _)| other == id)
                    && path.is_none_or(|path| {
                        path == plugin.path
                            || canonical_path_matches(Path::new(&plugin.path), query)
                    })
            }))
            .ok()?;
        }
        if query.is_explicit_path() {
            return same_installation(candidates.filter(|p| {
                shell::parse(&p.id).is_none() && path_matches_query(Path::new(&p.path), query)
            }))
            .ok()?;
        }
    }
    // A saved path is an explicit identity, even when its bundle is missing.
    if query.is_explicit_path() {
        return preferred(candidates.clone().filter(|plugin| plugin.path == query.raw)).or_else(
            || {
                preferred(
                    candidates
                        .filter(|plugin| canonical_path_matches(Path::new(&plugin.path), query)),
                )
            },
        );
    }

    // A VST2 scan ID can derive from a display name. An ambiguous match
    // must stop the search before a weaker alias selects another installation.
    let strict = candidates.clone().next()?.format == PluginFormat::Vst2;
    let exact = |predicate: &dyn Fn(&PluginInfo) -> bool| {
        let mut matches = candidates.clone().filter(|p| predicate(p));
        if strict {
            same_installation(matches)
        } else {
            Ok(matches.next())
        }
    };
    if let Some(found) = exact(&|p| p.id == query.raw).ok()? {
        return Some(found);
    }
    if let Some(found) = exact(&|p| p.name == query.raw).ok()? {
        return Some(found);
    }
    let candidates = candidates.filter(|p| !strict || crate::vst2::shell::parse(&p.id).is_none());
    let bundles = candidates.clone().filter(|p| {
        let path = Path::new(&p.path);
        path.file_name().and_then(|n| n.to_str()) == Some(query.raw())
            || path.file_stem().and_then(|n| n.to_str()) == Some(query.raw())
    });
    if let Some(found) = if strict {
        same_installation(bundles).ok()?
    } else {
        preferred(bundles)
    } {
        return Some(found);
    }
    let normalized = same_installation(
        candidates
            .clone()
            .filter(|p| plugin_matches_query(p, query)),
    );
    match normalized {
        Ok(Some(found)) => return Some(found),
        Err(()) if strict => return None,
        _ => {}
    }
    query.bundle_identifier.as_ref()?;
    let bundles = candidates.filter(|p| bundle_identifier_matches(Path::new(&p.path), query));
    if strict {
        same_installation(bundles).ok()?
    } else {
        preferred(bundles)
    }
}

pub(super) fn resolve_vst3<'a>(
    candidates: impl Iterator<Item = &'a PluginInfo> + Clone,
    query: &PluginQuery,
) -> Result<Option<&'a PluginInfo>, Vec<&'a PluginInfo>> {
    fn unique<'a>(
        matches: impl Iterator<Item = &'a PluginInfo>,
    ) -> Result<Option<&'a PluginInfo>, Vec<&'a PluginInfo>> {
        let mut candidates = Vec::new();
        for entry in matches {
            if !candidates.iter().any(|existing: &&PluginInfo| {
                existing.id == entry.id && existing.path == entry.path
            }) {
                candidates.push(entry);
            }
        }
        match candidates.len() {
            0 => Ok(None),
            1 => Ok(Some(candidates[0])),
            _ => Err(candidates),
        }
    }
    if let Some(class) = &query.vst3_class {
        return unique(candidates.filter(|plugin| {
            crate::parse_vst3_class_selector(&plugin.id).is_some_and(|id| id.cid == class.cid)
                && class.bundle.as_ref().is_none_or(|bundle| {
                    crate::parse_vst3_class_selector(&plugin.id)
                        .and_then(|known| known.bundle)
                        .unwrap_or_else(|| crate::bundle_key(Path::new(&plugin.path)))
                        == *bundle
                })
        }));
    }
    if query
        .raw
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("vst3:cid:"))
    {
        return Ok(None);
    }
    if query.is_explicit_path() {
        return Ok(preferred(candidates.filter(|plugin| {
            path_matches_query(Path::new(&plugin.path), query)
        })));
    }
    if let Some(plugin) = unique(candidates.clone().filter(|plugin| {
        plugin.id == query.raw
            || plugin.name == query.raw
            || crate::legacy_vst3_selector(&plugin.name) == query.raw
    }))? {
        return Ok(Some(plugin));
    }
    // Explicit bundle names keep their preferred instrument when unique.
    let bundle_matches = |plugin: &&PluginInfo| {
        let path = Path::new(&plugin.path);
        path.file_name().and_then(|name| name.to_str()) == Some(query.raw())
            || path.file_stem().and_then(|stem| stem.to_str()) == Some(query.raw())
    };
    let exact_bundles: Vec<_> = candidates.clone().filter(bundle_matches).collect();
    if let Some(first) = exact_bundles.first() {
        return if exact_bundles.iter().all(|plugin| plugin.path == first.path) {
            Ok(preferred(exact_bundles.into_iter()))
        } else {
            Err(exact_bundles)
        };
    }
    if let Some(plugin) = unique(
        candidates
            .clone()
            .filter(|plugin| plugin_matches_query(plugin, query)),
    )? {
        return Ok(Some(plugin));
    }
    let matching_bundles: Vec<_> = candidates
        .filter(|plugin| bundle_identifier_matches(Path::new(&plugin.path), query))
        .collect();
    if let Some(first) = matching_bundles.first()
        && matching_bundles
            .iter()
            .any(|plugin| plugin.path != first.path)
    {
        return Err(matching_bundles);
    }
    Ok(preferred(matching_bundles.into_iter()))
}

pub(super) fn preferred<'a>(
    mut candidates: impl Iterator<Item = &'a PluginInfo>,
) -> Option<&'a PluginInfo> {
    let first = candidates.next()?;
    if first.category == PluginCategory::Instrument {
        return Some(first);
    }
    candidates
        .find(|plugin| plugin.category == PluginCategory::Instrument)
        .or(Some(first))
}

/// Whether a plugin descriptor itself satisfies the query (no bundle-id I/O).
pub(super) fn plugin_matches_query(plugin: &PluginInfo, query: &PluginQuery) -> bool {
    if query.is_explicit_path() {
        return path_matches_query(Path::new(&plugin.path), query);
    }
    plugin.id == query.raw
        || plugin.name == query.raw
        || path_matches_query(Path::new(&plugin.path), query)
        || identifier_key(&plugin.id) == query.normalized
        || identifier_key(&plugin.name) == query.normalized
}

/// Whether a bundle path, its basename, or its normalized basename matches.
pub(super) fn path_matches_query(path: &Path, query: &PluginQuery) -> bool {
    if path.to_string_lossy() == query.raw {
        return true;
    }
    if canonical_path_matches(path, query) {
        return true;
    }
    if query.is_explicit_path() {
        return false;
    }
    let name = path.file_name().and_then(|name| name.to_str());
    let stem = path.file_stem().and_then(|stem| stem.to_str());
    if name == Some(query.raw()) || stem == Some(query.raw()) {
        return true;
    }
    stem.is_some_and(|stem| identifier_key(stem) == query.normalized)
}

pub(super) fn canonical_path_matches(path: &Path, query: &PluginQuery) -> bool {
    let Some(expected) = query.canonical_path.as_ref() else {
        return false;
    };
    std::fs::canonicalize(path).is_ok_and(|actual| &actual == expected)
}

/// Read `CFBundleIdentifier` from a bundle's Info.plist.
pub(super) fn read_bundle_identifier(bundle: &Path) -> Option<String> {
    let data = std::fs::read(bundle.join("Contents/Info.plist")).ok()?;
    let value = plist::Value::from_reader(std::io::Cursor::new(data)).ok()?;
    value
        .as_dictionary()?
        .get("CFBundleIdentifier")?
        .as_string()
        .map(str::to_owned)
}

/// Exact bundle-identifier comparison (case and format suffix are ignored).
pub(super) fn bundle_identifier_matches(bundle: &Path, query: &PluginQuery) -> bool {
    let Some(expected) = query.bundle_identifier.as_deref() else {
        return false;
    };
    bundle.is_dir()
        && read_bundle_identifier(bundle)
            .is_some_and(|actual| normalized_bundle_identifier(&actual) == expected)
}

fn same_installation<'a>(
    mut matches: impl Iterator<Item = &'a PluginInfo>,
) -> Result<Option<&'a PluginInfo>, ()> {
    let Some(first) = matches.next() else {
        return Ok(None);
    };
    if matches.all(|p| p.id == first.id && p.path == first.path) {
        Ok(Some(first))
    } else {
        Err(())
    }
}

pub(super) fn normalize_key(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(|character| character.to_lowercase())
        .collect()
}

pub(super) fn identifier_key(value: &str) -> String {
    normalize_key(strip_plugin_extension(strip_format_prefix(value.trim())))
}

fn strip_format_prefix(value: &str) -> &str {
    for prefix in ["vst3:", "clap:", "au:", "vst2:", "audio-unit:", "lv2:"] {
        if value
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        {
            return &value[prefix.len()..];
        }
    }
    value
}

fn strip_plugin_extension(value: &str) -> &str {
    for extension in [
        ".vst3",
        ".clap",
        ".component",
        ".lv2",
        ".vst",
        ".dll",
        ".so",
    ] {
        if let Some(stripped) = strip_suffix_ignore_ascii_case(value, extension) {
            return stripped;
        }
    }
    value
}

fn strip_suffix_ignore_ascii_case<'a>(value: &'a str, suffix: &str) -> Option<&'a str> {
    let start = value.len().checked_sub(suffix.len())?;
    let tail = value.get(start..)?;
    tail.eq_ignore_ascii_case(suffix).then(|| &value[..start])
}

fn normalized_bundle_identifier(value: &str) -> String {
    strip_plugin_extension(value.trim()).to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PluginCategory;

    fn plugin(id: &str, name: &str, path: &str) -> PluginInfo {
        PluginInfo {
            id: id.to_string(),
            name: name.to_string(),
            vendor: String::new(),
            format: PluginFormat::Vst3,
            path: path.to_string(),
            category: PluginCategory::Instrument,
            num_params: 0,
            version: None,
            architectures: vec![],
            state_abi: None,
        }
    }

    fn halcyon(path: &str) -> PluginInfo {
        plugin("vst3:halcyon_2", "Halcyon 2", path)
    }

    fn temp_dir(label: &str) -> PathBuf {
        oc_test_support::temp_dir("ocp-plugin-resolve", label)
    }

    fn write_bundle(root: &Path, identifier: &str) -> PathBuf {
        let bundle = root.join("Halcyon2.vst3");
        let contents = bundle.join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <string>{identifier}</string>
</dict>
</plist>
"#
            ),
        )
        .unwrap();
        bundle
    }

    #[test]
    fn duplicate_names_and_installations_require_an_explicit_class_choice() {
        let desc = |path: &str, cid| {
            let mut entry = crate::builtin::builtin_plugin_list().remove(0);
            entry.format = PluginFormat::Vst3;
            entry.id = crate::vst3_class_id_selector([cid; 16]);
            entry.name = "Shared Name".into();
            entry.path = path.into();
            entry
        };
        let first = desc("/one/Keys.vst3", 1);
        let second = desc("/two/Keys.vst3", 2);
        let duplicate = desc("/three/Keys.vst3", 1);
        let mut entries = [first.clone(), second.clone(), duplicate];
        crate::plugin_identity::qualify_installations(&mut entries);
        let resolve =
            |selector| resolve_vst3(entries.iter(), &PluginQuery::parse(selector).unwrap());
        for selector in ["Shared Name", "vst3:shared_name", first.id.as_str()] {
            assert!(resolve(selector).is_err(), "{selector}");
        }
        assert_eq!(resolve(&second.id).unwrap().unwrap().path, second.path);
        assert_eq!(resolve(&entries[0].id).unwrap().unwrap().path, first.path);
    }

    #[test]
    fn vst2_ambiguous_installations_require_an_explicit_path() {
        let mut a = plugin("vst2:gain", "Gain", "/a/Gain.dll");
        a.format = PluginFormat::Vst2;
        let mut b = a.clone();
        b.path = "/b/Gain.dll".into();
        for entries in [[a.clone(), b.clone()], [b.clone(), a.clone()]] {
            for name in ["Gain", "vst2:gain", "Gain.dll", "GAIN"] {
                assert!(
                    resolve_plugin(
                        &entries,
                        &PluginQuery::parse(name).unwrap(),
                        PluginFormat::Vst2
                    )
                    .is_none()
                );
            }
            let chosen = resolve_plugin(
                &entries,
                &PluginQuery::parse(&b.path).unwrap(),
                PluginFormat::Vst2,
            )
            .unwrap();
            assert_eq!(chosen.path, b.path);
        }
    }

    #[test]
    fn resolves_id_name_path_and_basename_forms() {
        let plugins = vec![
            halcyon("/plugins/Halcyon2.vst3"),
            plugin("vst3:halcyon", "Halcyon", "/plugins/Halcyon.vst3"),
            plugin("vst3:vital", "Vital", "/plugins/Vital.vst3"),
        ];
        for identifier in [
            "vst3:halcyon_2",
            "VST3:HALCYON_2",
            "/plugins/Halcyon2.vst3",
            "Halcyon2",
            "Halcyon2.vst3",
            "Halcyon 2",
            "halcyon 2",
            "halcyon2",
            "halcyon_2",
        ] {
            let query = PluginQuery::parse(identifier).unwrap();
            let found = resolve_plugin(&plugins, &query, PluginFormat::Vst3)
                .unwrap_or_else(|| panic!("{identifier} did not resolve"));
            assert_eq!(found.id, "vst3:halcyon_2", "{identifier}");
            assert_eq!(found.path, "/plugins/Halcyon2.vst3", "{identifier}");
        }
    }

    #[test]
    fn path_and_basename_default_to_the_instrument_class() {
        let path = "/plugins/Halcyon2.vst3";
        let instrument = halcyon(path);
        let mut effect = plugin("vst3:halcyon_2_fx", "Halcyon 2 FX", path);
        effect.category = PluginCategory::Effect;
        let plugins = vec![effect, instrument];
        for identifier in [path, "Halcyon2", "Halcyon2.vst3"] {
            let query = PluginQuery::parse(identifier).unwrap();
            assert_eq!(
                resolve_plugin(&plugins, &query, PluginFormat::Vst3)
                    .map(|plugin| plugin.id.as_str()),
                Some("vst3:halcyon_2"),
                "{identifier}"
            );
        }
    }

    #[test]
    fn exact_id_wins_over_a_normalized_competitor() {
        let plugins = vec![
            plugin("halcyon2", "Unrelated", "/plugins/Unrelated.vst3"),
            halcyon("/plugins/Halcyon2.vst3"),
        ];
        let query = PluginQuery::parse("halcyon2").unwrap();
        assert_eq!(
            resolve_plugin(&plugins, &query, PluginFormat::Vst3).map(|plugin| plugin.id.as_str()),
            Some("halcyon2")
        );
    }

    #[test]
    fn unrelated_identifiers_do_not_fuzzy_match() {
        let plugins = vec![
            halcyon("/plugins/Halcyon2.vst3"),
            plugin("vst3:surge_xt", "Surge XT", "/plugins/Surge XT.vst3"),
        ];
        for identifier in [
            "halcyon",
            "Halcyon 2 Extra",
            "halcyon_22",
            "com.acme.halcyon",
            "com.acme.halcyon2.VST3.extra",
            "Halcyon2.vst3.bak",
            "Surge",
        ] {
            let query = PluginQuery::parse(identifier).unwrap();
            assert!(
                resolve_plugin(&plugins, &query, PluginFormat::Vst3).is_none(),
                "{identifier} must not resolve"
            );
        }
    }

    #[test]
    fn explicit_missing_paths_do_not_match_normalized_class_ids_or_other_bundles() {
        let selector = "/missing/Example.vst3";
        let mistaken = plugin(
            "vst3:missingexample",
            "Missing Example",
            "/other/Example.vst3",
        );
        let want = PluginQuery::parse(selector).unwrap();
        assert!(!plugin_matches_query(&mistaken, &want));
        assert!(resolve_plugin(&[mistaken], &want, PluginFormat::Vst3).is_none());

        let exact = plugin("vst3:example", "Example", selector);
        assert!(plugin_matches_query(&exact, &want));
        assert!(resolve_plugin(&[exact], &want, PluginFormat::Vst3).is_some());
    }

    #[test]
    fn normalized_variants_require_a_unique_match() {
        let plugins = vec![
            plugin("vst3:a", "Halcyon 2", "/a/Halcyon2.vst3"),
            plugin("vst3:b", "Halcyon 2", "/b/Halcyon2.vst3"),
        ];
        let query = PluginQuery::parse("halcyon_2").unwrap();
        assert!(resolve_plugin(&plugins, &query, PluginFormat::Vst3).is_none());
    }

    #[test]
    fn bundle_identifier_is_read_from_info_plist() {
        let root = temp_dir("bundle-id");
        let bundle = write_bundle(&root, "com.acme.halcyon2.VST3");
        assert_eq!(
            read_bundle_identifier(&bundle).as_deref(),
            Some("com.acme.halcyon2.VST3")
        );
        let path = bundle.to_string_lossy().into_owned();
        let mut effect = plugin("vst3:halcyon_2_fx", "Halcyon 2 FX", &path);
        effect.category = PluginCategory::Effect;
        // Effect first: descriptor order must not decide the default class.
        let plugins = vec![effect, halcyon(&path)];
        for identifier in [
            "com.acme.halcyon2.VST3",
            "COM.ACME.HALCYON2.vst3",
            "com.acme.halcyon2",
            path.as_str(),
            "Halcyon2",
            "Halcyon2.vst3",
            "Halcyon 2",
        ] {
            let query = PluginQuery::parse(identifier).unwrap();
            assert_eq!(
                resolve_plugin(&plugins, &query, PluginFormat::Vst3)
                    .map(|plugin| plugin.id.as_str()),
                Some("vst3:halcyon_2"),
                "{identifier}"
            );
        }
        let query = PluginQuery::parse("Halcyon 2 FX").unwrap();
        assert_eq!(
            resolve_plugin(&plugins, &query, PluginFormat::Vst3).map(|plugin| plugin.id.as_str()),
            Some("vst3:halcyon_2_fx")
        );
        for identifier in ["com.acme.halcyon", "com.acme.halcyon2.VST3.extra"] {
            let query = PluginQuery::parse(identifier).unwrap();
            assert!(
                resolve_plugin(&plugins, &query, PluginFormat::Vst3).is_none(),
                "{identifier} must not resolve"
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_path_resolves_through_canonicalization() {
        let root = temp_dir("canonical");
        let bundle = root.join("Halcyon 2.vst3");
        std::fs::create_dir_all(bundle.join("Contents")).unwrap();
        let link = root.join("Linked.vst3");
        std::os::unix::fs::symlink(&bundle, &link).unwrap();
        let plugins = vec![halcyon(bundle.to_str().unwrap())];
        let query = PluginQuery::parse(link.to_str().unwrap()).unwrap();
        assert_eq!(
            resolve_plugin(&plugins, &query, PluginFormat::Vst3).map(|plugin| plugin.id.as_str()),
            Some("vst3:halcyon_2")
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
