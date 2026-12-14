//! A fresh authored projection, one offline graph and no external publication.
use super::*;
use crate::graph::contributions::Capture;
use crate::render_cancel::{CancelToken, RenderError};

/// Render additive pre-master contributions and the ordinary finished mix.
/// `pcm_budget` limits the estimated bytes of retained interleaved planes
/// and principal graph buffers, including delay lines and loudness scratch.
/// It excludes device state, decoded assets and allocator overhead. Conservative
/// estimates may refuse a pass whose realized peak would fit.
/// The written span is checked before native preparation. Reported device
/// tails and PDC are checked again as soon as they are known. Supply fresh
/// request-owned CLAP instances keyed by the full performance preset names.
/// Any engine warning causes this pass to fail. To cover host setup, wrap
/// it and this call in a fresh [`crate::render_warnings::RequestWarnings::run`]
/// scope. Check the scope separately after external teardown.
pub fn render_authored_contributions(
    project: &oc_dsl::authored::Project,
    soundfont: &Path,
    plugin_instances: &mut HashMap<String, ClapInstance>,
    options: RenderOptions<'_>,
    pcm_budget: usize,
) -> Result<ContributionRender, RenderError> {
    let warnings = crate::render_warnings::RequestWarnings::current_or_new();
    warnings.run(|| {
        let cancel = options.cancel.clone();
        let check = || {
            if cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
                Err(RenderError::Cancelled)
            } else {
                Ok(())
            }
        };
        check()?;
        let mut cache = crate::render_cache::RenderCache::new();
        validate_export_bounds(&mut cache, &options)?;
        let sample_rate = options.sample_rate;
        if sample_rate == 0 {
            return Err(RenderError::Message(
                "invalid contribution sample rate".into(),
            ));
        }
        let export = project
            .lower_with_contributions()
            .map_err(|e| RenderError::Message(e.to_string()))?;
        let score = &export.score;
        let capture = Capture::plan(
            score,
            &export.contributions,
            sample_rate,
            pcm_budget,
            cancel.clone(),
        )
        .map_err(RenderError::Message)?;
        let end = oc_dsl::arrangement::content_end_quarter(score).map_err(RenderError::Message)?;
        let clock =
            oc_dsl::timing::ProjectClock::new(&score.properties).map_err(RenderError::Message)?;
        let written = clock
            .sample_at_quarter(end, sample_rate)
            .map_err(RenderError::Message)?;
        let minimum = (options.minimum_duration_seconds * f64::from(sample_rate)).ceil() as u64;
        let release =
            u64::from(sample_rate) * u64::from(crate::render_cache::DEFAULT_RENDER_TAIL_SECONDS);
        let frames = usize::try_from(
            written
                .checked_add(release)
                .ok_or_else(|| RenderError::Message("contribution span overflow".into()))?
                .max(minimum),
        )
        .map_err(|_| RenderError::Message("contribution span overflow".into()))?;
        capture.admit(frames).map_err(RenderError::Message)?;
        check()?;
        cache.capture_contributions(capture);
        let (mix, mut cache) = render_full_for_export_with_options_and_cache(
            score,
            soundfont,
            plugin_instances,
            options,
            cache,
        )?;
        let capture = cache
            .contributions
            .take()
            .ok_or_else(|| RenderError::Message("missing contribution capture".into()))?;
        drop(cache);
        let result = capture.finish(mix, sample_rate, export.contributions);
        if crate::render_cancel::stopped(cancel.as_ref()) {
            return Err(RenderError::Cancelled);
        }
        let result = result.map_err(RenderError::Message)?;
        if !warnings.is_empty() {
            return Err(RenderError::Message(format!(
                "Contribution render refused: {}",
                warnings.messages().join("; ")
            )));
        }
        Ok(result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::authored::parse;

    fn options() -> RenderOptions<'static> {
        let mut options = RenderOptions::new(8000, Default::default());
        options.output_gain_db = -3.0;
        options
    }

    #[test]
    fn one_pass_matches_normal_export_and_groups_two_sources_on_one_row() {
        let doc = parse(
            r#"@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}
@clip motif
  - one | preset: tone
    C4 q
  - two | preset: tone, routes: [master]
    E4 q
@track row
  clip: motif [0 - 1]
@master | vol: -6dB"#,
        )
        .unwrap();
        let sf = Path::new("unused.sf2");
        let result =
            render_authored_contributions(&doc, sf, &mut HashMap::new(), options(), 1 << 24)
                .unwrap();
        let (mix, _) = render_full_for_export_with_options(
            &doc.lower().unwrap(),
            sf,
            &mut HashMap::new(),
            options(),
        )
        .unwrap();
        assert_eq!(mix, result.mix());
        assert_eq!(result.sample_rate(), 8000);
        assert_eq!(result.map().sources().len(), 2);
        assert!(mix.iter().any(|s| s.abs() > 0.001));
        assert_ne!(mix, result.pre_master());
        assert_eq!(result.pre_master().len(), mix.len());
        assert_eq!(result.contributors().len(), 1);
        assert_eq!(
            result.contributors()[0].owner,
            ContributionOwner::Row(doc.tracks[0].id)
        );
        assert_eq!(result.contributors()[0].samples, result.pre_master());
        assert!(result.peak_error() <= result.peak_bound());
    }

    #[test]
    fn admission_and_cancellation_precede_missing_media() {
        let doc = parse("@track t\n  @clip a [0 - 1] | sample: \"missing.wav\"").unwrap();
        let sf = Path::new("unused.sf2");
        let empty = tempfile::tempdir().unwrap();
        let render = |budget, cancel| {
            let mut request = options();
            request.resource_root = Some(empty.path());
            request.cancel = cancel;
            render_authored_contributions(&doc, sf, &mut HashMap::new(), request, budget)
                .unwrap_err()
        };
        // A missing file produces its own failure when storage is admitted.
        let failure = render(1, None);
        assert!(matches!(failure, RenderError::Message(_)));
        assert_ne!(failure, render(1 << 24, None));
        let token = CancelToken::new();
        token.cancel();
        assert_eq!(render(usize::MAX, Some(token)), RenderError::Cancelled);
    }

    fn tone() -> oc_dsl::authored::Project {
        parse(
            r#"@preset p | source: builtin, plugin: "builtin.test_tone"
@track row
  @clip lead [0 - 1]
    - one | preset: p
      C4 q"#,
        )
        .unwrap()
    }

    #[test]
    fn cancellation_at_the_final_mix_report_discards_the_pass() {
        let token = CancelToken::new();
        let mut request = options();
        request.cancel = Some(token.clone());
        let stop = token.clone();
        request.progress = Some(Box::new(move |progress| {
            if progress.stage == crate::render_cancel::RenderStage::Mixing
                && progress.fraction >= 1.0
            {
                stop.cancel();
            }
        }));
        let result = render_authored_contributions(
            &tone(),
            Path::new("unused.sf2"),
            &mut HashMap::new(),
            request,
            1 << 24,
        );
        assert!(token.is_cancelled());
        assert!(matches!(result, Err(RenderError::Cancelled)));
    }

    #[test]
    fn a_missing_clap_instance_never_uses_a_fallback_instrument() {
        let doc = parse(
            r#"@preset p | source: clap, plugin: "instrument"
@track row
  @clip lead [0 - 1]
    - one | preset: p
      C4 q"#,
        )
        .unwrap();
        let error = render_authored_contributions(
            &doc,
            Path::new("unused.sf2"),
            &mut HashMap::new(),
            options(),
            1 << 24,
        )
        .unwrap_err();
        assert!(matches!(error, RenderError::Message(_)));
        let normal = render_full_for_export_with_options(
            &doc.lower().unwrap(),
            Path::new("unused.sf2"),
            &mut HashMap::new(),
            options(),
        );
        assert_eq!(Some(error), normal.err());
    }

    #[test]
    fn a_host_warning_refuses_only_the_affected_request() {
        let doc = tone();
        let render = || {
            render_authored_contributions(
                &doc,
                Path::new("unused.sf2"),
                &mut HashMap::new(),
                options(),
                1 << 24,
            )
        };
        let request = crate::render_warnings::RequestWarnings::default();
        let error = request.run(|| {
            crate::render_warnings::push("using default patch");
            render().unwrap_err()
        });
        assert!(matches!(error, RenderError::Message(_)));
        assert_eq!(request.messages(), ["using default patch"]);
        let service = crate::render_warnings::RequestWarnings::default();
        let result = service.run(|| {
            crate::render_warnings::offline_failure("offline service".into());
            render()
        });
        assert!(matches!(result, Err(RenderError::Message(_))));
        assert_eq!(service.messages(), ["offline service"]);
        assert_eq!(request.messages(), ["using default patch"]);
        assert!(render().is_ok());
    }

    #[test]
    fn a_silent_kit_substitution_from_an_offline_worker_fails_the_pass() {
        let doc = parse(
            r#"@kit k
  pad aux | note: 108
@track drums
  @clip beat [0 - 1]
    - kit | preset: k
      aux q"#,
        )
        .unwrap();
        let request = crate::render_warnings::RequestWarnings::default();
        let result = request.run(|| {
            render_authored_contributions(
                &doc,
                Path::new("unused.sf2"),
                &mut HashMap::new(),
                options(),
                1 << 24,
            )
        });
        assert!(matches!(result, Err(RenderError::Message(_))));
        assert!(!request.is_empty());
    }
}
