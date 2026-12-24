use super::*;
use syntax::{span, split};

/// Diagnostics stop at the first exhausted budget, including expansions of
/// shared controls. No recursive graph walk or unbounded error collection.
pub(super) type Check<T = ()> = Result<T, Option<ByteSpan>>;

#[derive(Clone, Copy)]
pub(super) struct Site<'a> {
    pub owner: &'a str,
    pub entry: Option<&'a str>,
    pub span: Option<ByteSpan>,
}
impl Site<'_> {
    pub fn at(self, span: Option<ByteSpan>) -> Self {
        Self {
            span: span.or(self.span),
            ..self
        }
    }
}

pub(super) struct Report<'a> {
    doc: Option<&'a Document<'a>>,
    lines: HashMap<usize, &'a Line<'a>>,
    pub controls: Vec<&'a Line<'a>>,
    pub links: Vec<&'a Line<'a>>,
    pub control_receivers: Option<ControlReceivers>,
    pub placements: Option<placement::Dependencies>,
    findings: Vec<Finding>,
    combined_limit: usize,
    work: usize,
    bytes: usize,
    finding_bytes: usize,
}

impl<'a> Report<'a> {
    pub fn new(doc: Option<&'a Document<'a>>, caps: &Capabilities) -> Self {
        let limits = SourceLimits::default();
        let mut r = Self {
            doc,
            lines: HashMap::new(),
            controls: vec![],
            links: vec![],
            control_receivers: None,
            placements: None,
            findings: vec![],
            combined_limit: MAX_DIAGNOSTICS.saturating_sub(doc.map_or(0, |d| d.warnings.len())),
            work: limits.max_index_entries,
            bytes: limits
                .document
                .max_decoded_bytes
                .min(caps.max_expansion_bytes.unwrap_or(usize::MAX)),
            finding_bytes: 0,
        };
        if let Some(d) = doc {
            let mut todo = d.source.blocks.iter().collect::<Vec<_>>();
            while let Some(line) = todo.pop() {
                r.lines.insert(line.span.start(), line);
                todo.extend(&line.children);
            }
            for line in &d.source.blocks {
                match line.text.split_whitespace().next() {
                    Some("@control_source") => r.controls.push(line),
                    Some("@control_link") => r.links.push(line),
                    _ => {}
                }
            }
        }
        r
    }
    pub fn version_site(&self) -> Site<'static> {
        Site {
            owner: "@ocp",
            entry: None,
            span: self
                .doc
                .and_then(|doc| doc.source.blocks.first())
                .map(|line| line.span),
        }
    }
    pub fn line(&self, id: u64) -> Option<&'a Line<'a>> {
        let at = self
            .doc?
            .lines
            .get(usize::try_from(id).ok()?.checked_sub(1)?)?;
        self.lines.get(&at.start()).copied()
    }
    pub fn site<'b>(&self, id: u64, owner: &'b str) -> Site<'b> {
        Site {
            owner,
            entry: None,
            span: self.line(id).map(|l| l.span),
        }
    }
    pub fn token(&self, token: &str) -> Option<ByteSpan> {
        Some(span(self.doc?.source.text, token))
    }
    pub fn value(&self, line: Option<&'a Line<'a>>, field: &str) -> Option<&'a str> {
        let l = line?;
        let header = split(l.text, '|');
        let props = header.get(1).copied().or_else(|| l.text.strip_prefix("->"));
        props
            .into_iter()
            .chain(l.children.iter().map(|c| c.text))
            .find_map(|s| {
                split(s, ',').into_iter().find_map(|p| {
                    let (k, v) = p.split_once(':')?;
                    (k.trim() == field).then_some(v.trim())
                })
            })
    }
    pub fn field(&self, id: u64, key: &str) -> Option<ByteSpan> {
        self.token(self.value(self.line(id), key)?)
    }
    /// The reader puts an unqualified list first, then named groups in
    /// declaration order. Its implicit selector belongs to the effects key.
    pub fn effect_selectors(&self, preset: PresetId) -> std::vec::IntoIter<ByteSpan> {
        let mut selectors = vec![];
        if let Some(block) = self
            .line(preset.0)
            .and_then(|l| l.children.iter().find(|l| l.text == "effects:"))
        {
            if block.children.iter().any(|l| l.text.starts_with("- ")) {
                selectors.push(block.span);
            }
            selectors.extend(block.children.iter().filter_map(|l| {
                l.text
                    .strip_suffix(':')
                    .filter(|s| s.starts_with("out("))
                    .and_then(|selector| self.token(selector))
            }));
        }
        selectors.into_iter()
    }
    pub fn point_value(&self, id: PointId) -> Option<ByteSpan> {
        let tokens = split(self.line(id.0)?.text, ' ');
        self.token(tokens.get(usize::from(tokens.first()?.starts_with('@')))?)
    }
    pub fn assignments(&self, device: Device) -> Option<Vec<(ByteSpan, ByteSpan)>> {
        let (body, separator) = match device {
            Device::Preset(id) => {
                let map = self.value(self.line(id.0), "params")?;
                (syntax::wrapped(map, '{', '}').ok()?, ':')
            }
            Device::Effect(id) => {
                let entry = self.line(id.0)?.text;
                let head = split(entry, ':')[0];
                (entry[head.len()..].trim().strip_prefix(':')?, '=')
            }
        };
        split(body, ',')
            .into_iter()
            .map(|p| {
                let parts = split(p, separator);
                Some((self.token(parts.first()?)?, self.token(parts.get(1)?)?))
            })
            .collect()
    }
    pub fn reserve(&mut self, n: usize, site: Site) -> Check {
        self.bytes = self.bytes.checked_sub(n).ok_or(site.span)?;
        Ok(())
    }
    pub fn expand<T>(&mut self, count: usize, site: Site) -> Check {
        self.charge(count, site)?;
        self.reserve(
            count
                .checked_mul(std::mem::size_of::<T>())
                .ok_or(site.span)?,
            site,
        )
    }
    pub fn charge(&mut self, n: usize, site: Site) -> Check {
        self.work = self.work.checked_sub(n).ok_or(site.span)?;
        Ok(())
    }
    pub fn issue(&mut self, site: Site, kind: FindingKind) -> Check {
        self.related(site, kind, None)
    }
    pub fn related(&mut self, site: Site, kind: FindingKind, related: Option<ByteSpan>) -> Check {
        let n = self.findings.len();
        let finding = Finding {
            kind,
            owner: site.owner.into(),
            entry: site.entry.map(String::from),
            span: site.span,
            related: related.into_iter().collect(),
        };
        // An all-warning document may reclaim space from precision hints.
        // An error keeps the original combined limit and its first excess site.
        if n >= self.combined_limit
            && (finding.severity() == Severity::Error
                || (n == self.combined_limit
                    && self
                        .findings
                        .iter()
                        .any(|f| f.severity() == Severity::Error)))
        {
            return Err(self
                .findings
                .get(self.combined_limit)
                .map_or(site.span, |f| f.span));
        }
        if n == MAX_DIAGNOSTICS {
            return Err(site.span);
        }
        let before = self.bytes;
        charge_finding(&mut self.bytes, &finding).map_err(|_| site.span)?;
        self.finding_bytes += before - self.bytes;
        self.findings.push(finding);
        Ok(())
    }
    pub fn finding_budget(&self) -> usize {
        self.bytes + self.finding_bytes
    }
    pub fn finish(mut self, result: Check) -> Vec<Finding> {
        if let Err(span) = result {
            self.findings.clear();
            self.findings.push(Finding {
                kind: FindingKind::Limit,
                span,
                owner: "project".into(),
                entry: None,
                related: vec![],
            });
        }
        self.findings.sort_by_key(|f| f.span.map(ByteSpan::start));
        self.findings
    }
}

pub(super) fn charge_finding(bytes: &mut usize, finding: &Finding) -> serde_json::Result<()> {
    serde_json::to_writer(ByteBudget(bytes), finding)
}

// Many findings may refer to the same long owner or capability inventory.
struct ByteBudget<'a>(&'a mut usize);
impl std::io::Write for ByteBudget<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        *self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(std::io::ErrorKind::WriteZero)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
