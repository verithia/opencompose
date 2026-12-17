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
    canonical: &str,
    target: MixOwner,
    key: &str,
) -> Result<String, Issue> {
    let before = parse_document(source)?;
    let after = parse_document(canonical)?;
    let updated = owner(&after, target)?.ok_or_else(missing)?;
    let nl = newline(source);
    let Some(original) = owner(&before, target)? else {
        let mut output = source.to_owned();
        if !output.is_empty() && !output.ends_with('\n') {
            output.push_str(nl);
        }
        output.push_str(&canonical[updated.span.start()..end(updated)].replace('\n', nl));
        output.push_str(nl);
        return Ok(output);
    };
    let value = &canonical[updated.property_range(key).ok_or_else(missing)?];
    let prior = original.property_range(key).or_else(|| {
        (key == "vol")
            .then(|| original.property_range("volume"))
            .flatten()
    });
    let patch = if let Some(prior) = prior {
        (prior, value.to_owned())
    } else {
        insert(source, original, &format!("{key}: {value}"), 0)?
    };
    apply(source, vec![patch])
}
