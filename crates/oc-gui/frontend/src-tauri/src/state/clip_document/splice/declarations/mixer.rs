use super::*;

#[derive(Clone, Copy)]
pub(crate) enum MixOwner {
    Bus(usize),
    Sample(usize),
    Master,
}

fn owner<'a>(doc: &'a Document<'_>, target: MixOwner) -> Result<Option<&'a Line<'a>>, Issue> {
    match target {
        MixOwner::Bus(index) => Ok(Some(line(
            doc,
            doc.project.buses.get(index).ok_or_else(missing)?.id.0,
        )?)),
        MixOwner::Sample(index) => Ok(Some(line(
            doc,
            doc.project
                .definitions()
                .nth(index)
                .ok_or_else(missing)?
                .id
                .0,
        )?)),
        MixOwner::Master => Ok(master_line(doc)),
    }
}

pub(crate) fn mix_property(
    source: &str,
    after: &Document<'_>,
    target: MixOwner,
    key: &str,
) -> Result<String, Issue> {
    let before = parse_document(source)?;
    let canonical = after.source.text;
    let updated = owner(after, target)?.ok_or_else(missing)?;
    let nl = newline(source);
    let Some(original) = owner(&before, target)? else {
        let mut append = String::new();
        if !source.is_empty() && !source.ends_with('\n') {
            append.push_str(nl);
        }
        append_canonical_block(
            &mut append,
            &canonical[updated.span.start()..end(updated)],
            nl,
        )?;
        let at = source.len();
        return render_splices(source, vec![(at..at, append)]);
    };
    let patch = property_patch(source, original, canonical, updated, key, nl)?;
    render_splices(source, vec![patch])
}

pub(crate) fn mix_patch(
    reader: &OwnedEditSession,
    project: &Project,
    target: MixOwner,
    key: &str,
) -> Option<SourcePatch> {
    let (original, canonical) = match target {
        MixOwner::Bus(i) => (
            reader.bus_block(i)?,
            oc_dsl::authored::serialize_bus(project, i).ok()?,
        ),
        // Inline samples follow the shared definitions in definitions().
        MixOwner::Sample(i) if i < project.clips.len() => (
            reader.clip_block(i)?,
            oc_dsl::authored::serialize_clip(project, i).ok()?,
        ),
        _ => return None,
    };
    let syntax = scan_source(&canonical).ok()?;
    let [updated] = syntax.blocks.as_slice() else {
        return None;
    };
    let patch = property_patch(
        reader.text(),
        &original,
        &canonical,
        updated,
        key,
        reader.newline(),
    )
    .ok()?;
    SourcePatch::new(reader.text(), vec![patch])
}

fn property_patch(
    source: &str,
    original: &Line<'_>,
    canonical: &str,
    updated: &Line<'_>,
    key: &str,
    nl: &str,
) -> Result<Patch, Issue> {
    let value = &canonical[updated.property_range(key).ok_or_else(missing)?];
    let prior = original.property_range(key).or_else(|| {
        (key == "vol")
            .then(|| original.property_range("volume"))
            .flatten()
    });
    if let Some(prior) = prior {
        Ok((prior, value.to_owned()))
    } else {
        append_within_owner(source, original, &format!("{key}: {value}"), 0, nl)
    }
}
