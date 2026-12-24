//! One bounded immutable bank snapshot shared by subset and full fallback.
use std::io::{self, Read};

use super::*;

#[cfg(test)]
#[path = "../../../../tests/suite/sf2_builder/mod.rs"]
mod sf2_builder;

pub(super) const MAX_INPUT_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(super) enum InputError {
    #[error("SoundFont input exceeds the {limit}-byte streaming preparation limit")]
    TooLarge { limit: usize },
    #[error("cannot read SoundFont input: {0}")]
    Io(#[from] io::Error),
    #[error("cannot allocate bounded SoundFont input: {0}")]
    Allocation(#[from] std::collections::TryReserveError),
    #[error("SoundFont input changed while its streaming snapshot was read")]
    SourceChanged,
}

pub(super) struct BankSnapshot {
    pub bytes: Vec<u8>,
    pub(super) key: PathBuf,
    pub(super) stamp: Option<FileStamp>,
    pub(super) epoch: u64,
}

impl BankSnapshot {
    pub(super) fn matches(&self, bank: &BankFile) -> bool {
        bank.epoch == self.epoch
            && bank_cache_epoch() == self.epoch
            && bank.key == self.key
            && bank.stamp.is_some()
            && bank.stamp == self.stamp
    }

    /// Read a bounded prepared bank snapshot.
    #[cfg(test)]
    fn read(path: &Path) -> Result<Self, InputError> {
        Self::read_open(BankFile::open(path)?)
    }

    pub(super) fn read_open(mut bank: BankFile) -> Result<Self, InputError> {
        let bytes = read_bounded(&mut bank.file, bank.length, MAX_INPUT_BYTES)?;
        if !bank.unchanged(bytes.len())? {
            return Err(InputError::SourceChanged);
        }
        Ok(Self {
            bytes,
            key: bank.key,
            stamp: bank.stamp,
            epoch: bank.epoch,
        })
    }

    /// Reuse completed full-bank entries and preserve their existing LRU policy.
    /// A miss parses this exact admitted snapshot outside the global cache lock;
    /// it never reopens the path or waits behind another bank's decoder.
    pub fn full_font(&self, output_limit: usize) -> Result<Arc<SoundFont>, String> {
        if let Some(stamp) = &self.stamp
            && let Some(font) = SoundFont::ready_shared_identity(&self.key, stamp, self.epoch)
        {
            font.check_preparation_limit(output_limit)
                .map_err(|error| error.to_string())?;
            return Ok(font);
        }
        let font = Arc::new(
            SoundFont::parse_prepared_fallback(&self.bytes, output_limit)
                .map_err(|error| error.to_string())?,
        );
        if let Some(stamp) = self.stamp
            && file_identity(&self.key) == Some(stamp)
            && let Ok(mut cache) = shared_banks().try_lock()
            && bank_cache_epoch() == self.epoch
        {
            // Another loader may have completed the same snapshot while this
            // one parsed. Reuse its owner; no I/O or decoding occurs under lock.
            if let Some(existing) = cache.get(&self.key, &stamp) {
                existing
                    .check_preparation_limit(output_limit)
                    .map_err(|error| error.to_string())?;
                cache.touch(&self.key);
                return Ok(existing);
            }
            cache.insert(self.key.clone(), stamp, Arc::clone(&font));
        }
        Ok(font)
    }
}

fn read_bounded(
    reader: &mut impl Read,
    announced_bytes: u64,
    limit: usize,
) -> Result<Vec<u8>, InputError> {
    if announced_bytes > limit as u64 {
        return Err(InputError::TooLarge { limit });
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(announced_bytes as usize)?;
    let mut block = [0_u8; 8192];
    loop {
        let remaining = limit - bytes.len();
        if remaining == 0 {
            // The overflow byte stays on the stack. The owned input vector
            // never stores or reserves limit+1 bytes, even if metadata lied.
            let mut overflow = [0_u8; 1];
            match reader.read(&mut overflow) {
                Ok(0) => return Ok(bytes),
                Ok(_) => return Err(InputError::TooLarge { limit }),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
        let take = remaining.min(block.len());
        match reader.read(&mut block[..take]) {
            Ok(0) => return Ok(bytes),
            Ok(count) => {
                bytes.try_reserve_exact(count)?;
                bytes.extend_from_slice(&block[..count]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct ObservedReader {
        bytes: Cursor<Vec<u8>>,
        calls: usize,
        interrupt_once: bool,
    }

    impl Read for ObservedReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            if std::mem::take(&mut self.interrupt_once) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.bytes.read(buffer)
        }
    }

    fn reader(bytes: &[u8]) -> ObservedReader {
        ObservedReader {
            bytes: Cursor::new(bytes.to_vec()),
            calls: 0,
            interrupt_once: false,
        }
    }

    #[test]
    fn bounded_bank_input_rejects_oversized_metadata_before_any_read() {
        let mut reader = reader(b"abc");
        assert!(matches!(
            read_bounded(&mut reader, 5, 4),
            Err(InputError::TooLarge { limit: 4 })
        ));
        assert_eq!(reader.calls, 0);
    }

    #[test]
    fn bounded_bank_input_accepts_exact_cap_and_retries_interrupted_read() {
        let mut reader = reader(b"abcd");
        reader.interrupt_once = true;
        let bytes = read_bounded(&mut reader, 1, 4).unwrap();
        assert_eq!(bytes, b"abcd");
        assert_eq!(reader.bytes.position(), 4);
        assert!(bytes.capacity() <= 4);
    }

    #[test]
    fn bounded_bank_input_growth_probe_consumes_only_one_overflow_byte() {
        let mut reader = reader(b"abcdefghi");
        assert!(matches!(
            read_bounded(&mut reader, 1, 4),
            Err(InputError::TooLarge { limit: 4 })
        ));
        assert_eq!(reader.bytes.position(), 5);
    }

    #[test]
    fn bounded_bank_input_zero_cap_handles_empty_input_and_refuses_one_byte() {
        assert!(read_bounded(&mut Cursor::new([]), 0, 0).unwrap().is_empty());
        let mut reader = reader(b"a");
        assert!(matches!(
            read_bounded(&mut reader, 0, 0),
            Err(InputError::TooLarge { limit: 0 })
        ));
        assert_eq!(reader.bytes.position(), 1);
    }

    #[test]
    fn full_fallback_keeps_its_admitted_bytes_when_the_source_is_replaced() {
        let _cache = super::super::super::tests::take_cache_for_test();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("snapshot.sf2");
        let original = include_bytes!("../../../../tests/fixtures/minimal-test.sf2");
        std::fs::write(&path, original).unwrap();
        let snapshot = BankSnapshot::read(&path).unwrap();
        std::fs::write(&path, b"replacement is not a SoundFont").unwrap();
        let font = snapshot.full_font(MAX_LOGICAL_BYTES).unwrap();
        let expected = SoundFont::parse(original).unwrap();
        assert_eq!(font.sample_bank.frames(), expected.sample_bank.frames());
        assert_eq!(font.presets.len(), expected.presets.len());
        assert!(SoundFont::ready_shared(&path).is_none());
    }

    #[test]
    fn full_fallback_reuses_the_completed_shared_bank_owner() {
        let _cache = super::super::super::tests::take_cache_for_test();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("shared.sf2");
        std::fs::write(
            &path,
            include_bytes!("../../../../tests/fixtures/minimal-test.sf2"),
        )
        .unwrap();
        let first = BankSnapshot::read(&path)
            .unwrap()
            .full_font(MAX_LOGICAL_BYTES)
            .unwrap();
        let second = BankSnapshot::read(&path)
            .unwrap()
            .full_font(MAX_LOGICAL_BYTES)
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn an_unverifiable_bank_remains_loadable_without_cache_publication() {
        let _cache = super::super::super::tests::take_cache_for_test();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("unstamped.sf2");
        let bytes = include_bytes!("../../../../tests/fixtures/minimal-test.sf2");
        std::fs::write(&path, bytes).unwrap();
        let mut bank = BankFile::open(&path).unwrap();
        bank.stamp = None;
        let snapshot = BankSnapshot::read_open(bank).unwrap();
        assert_eq!(snapshot.bytes, bytes);
        assert!(snapshot.full_font(MAX_LOGICAL_BYTES).is_ok());
        assert!(SoundFont::ready_shared(&path).is_none());
    }

    #[test]
    fn invalidated_full_snapshot_cannot_repopulate_or_read_the_new_cache_entry() {
        let _cache = super::super::super::tests::take_cache_for_test();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("invalidated.sf2");
        std::fs::write(
            &path,
            include_bytes!("../../../../tests/fixtures/minimal-test.sf2"),
        )
        .unwrap();
        let snapshot = BankSnapshot::read(&path).unwrap();
        let prior = SoundFont::load_shared(&path).unwrap();
        SoundFont::invalidate_shared(&path);
        // Keep the exact size and mtime so only explicit invalidation can
        // distinguish this snapshot from a new admission.
        assert_eq!(file_identity(&path), snapshot.stamp);

        let late = snapshot.full_font(MAX_LOGICAL_BYTES).unwrap();
        assert!(!Arc::ptr_eq(&prior, &late));
        assert!(SoundFont::ready_shared(&path).is_none());
        let current = SoundFont::load_shared(&path).unwrap();
        assert!(!Arc::ptr_eq(&late, &current));
        let repeat = snapshot.full_font(MAX_LOGICAL_BYTES).unwrap();
        assert!(!Arc::ptr_eq(&repeat, &current));
        let fresh = BankSnapshot::read(&path)
            .unwrap()
            .full_font(MAX_LOGICAL_BYTES)
            .unwrap();
        assert!(Arc::ptr_eq(&fresh, &current));
    }

    fn ogg_bank() -> Vec<u8> {
        let mut bank = include_bytes!("../../../../tests/fixtures/minimal-test.sf2").to_vec();
        let ogg = include_bytes!("../../../../tests/fixtures/sf3-tone-22050.ogg");
        let smpl = bank.windows(4).position(|chunk| chunk == b"smpl").unwrap();
        let old_size = u32::from_le_bytes(bank[smpl + 4..smpl + 8].try_into().unwrap()) as usize;
        let sdta = bank.windows(4).position(|chunk| chunk == b"sdta").unwrap();
        let old_list_size = u32::from_le_bytes(bank[sdta - 4..sdta].try_into().unwrap());
        let mut payload = ogg.to_vec();
        if !payload.len().is_multiple_of(2) {
            payload.push(0);
        }
        bank.splice(smpl + 8..smpl + 8 + old_size, payload.iter().copied());
        bank[smpl + 4..smpl + 8].copy_from_slice(&(ogg.len() as u32).to_le_bytes());
        bank[sdta - 4..sdta].copy_from_slice(
            &(old_list_size - old_size as u32 + payload.len() as u32).to_le_bytes(),
        );
        let riff_size = (bank.len() - 8) as u32;
        bank[4..8].copy_from_slice(&riff_size.to_le_bytes());
        let record = bank.windows(4).rposition(|chunk| chunk == b"shdr").unwrap() + 8;
        bank[record + 20..record + 24].copy_from_slice(&0_u32.to_le_bytes());
        bank[record + 24..record + 28].copy_from_slice(&(ogg.len() as u32).to_le_bytes());
        bank[record + 28..record + 36].fill(0);
        bank
    }

    #[test]
    fn one_build_indexes_distinct_program_masks_once_and_keeps_their_pcm_separate() {
        use super::super::StreamingBankPreparation;
        use crate::interpret::MidiMessage;
        use crate::sf2::Sf2Renderer;
        use sf2_builder::{Font, Sample, generators};

        let _cache = super::super::super::tests::take_cache_for_test();
        let directory = tempfile::tempdir().unwrap();
        let mut font = Font::new("Scoped SF3 layout");
        font.compressed = true;
        for sample in 0..3 {
            font.add_sample(Sample::ogg(
                &format!("Tone {sample}"),
                22_050,
                60,
                22_050,
                0,
                22_050,
                include_bytes!("../../../../tests/fixtures/sf3-tone-22050.ogg").to_vec(),
            ));
        }
        for (program, sample) in [(0, 0), (1, 2)] {
            let instrument =
                font.add_instrument("Tone", vec![vec![(generators::SAMPLE_ID, sample)]]);
            font.add_preset(
                "Tone",
                0,
                program,
                vec![vec![(generators::INSTRUMENT, instrument as i16)]],
            );
        }
        let bytes = font.bytes();
        let path = directory.path().join("scoped.sf3");
        std::fs::write(&path, &bytes).unwrap();
        let complete = Arc::new(SoundFont::parse(&bytes).unwrap());
        let mut preparation = StreamingBankPreparation::default();
        let change = |program| MidiMessage::ProgramChange {
            channel: 0,
            program,
        };
        let note = MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 100,
        };
        let prepare = |program, preparation: &mut StreamingBankPreparation| {
            Sf2Renderer::new_streaming_in(
                48_000,
                &path,
                [&change(program), &note],
                false,
                Default::default(),
                preparation,
            )
            .unwrap()
        };

        let mut first = prepare(0, &mut preparation);
        let mut second = prepare(1, &mut preparation);
        assert_eq!((preparation.reads, preparation.indexes), (1, 1));
        assert!(!std::ptr::eq(first.font(), second.font()));
        let first_frame = complete.sample_headers[0].start as usize + 1024;
        let last_frame = complete.sample_headers[2].start as usize + 1024;
        assert_eq!(
            first.font().sample_bank.point(first_frame),
            complete.sample_bank.point(first_frame)
        );
        assert_eq!(first.font().sample_bank.point(last_frame), 0.0);
        assert_eq!(second.font().sample_bank.point(first_frame), 0.0);
        assert_eq!(
            second.font().sample_bank.point(last_frame),
            complete.sample_bank.point(last_frame)
        );
        let original_stamp = file_identity(&path).unwrap();
        font.samples[2].root_key = 72;
        let replacement = font.bytes();
        let staged = directory.path().join("replacement.sf3");
        std::fs::write(&staged, &replacement).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&staged)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(original_stamp.modified))
            .unwrap();
        std::fs::rename(staged, &path).unwrap();
        let replacement_stamp = file_identity(&path).unwrap();
        assert_eq!(replacement_stamp.length, original_stamp.length);
        assert_eq!(replacement_stamp.modified, original_stamp.modified);
        assert_ne!(replacement_stamp.identity, original_stamp.identity);
        // Both an exact global mask and the scope-local layout still belong
        // to the old file. Neither may satisfy this second-mask request.
        let mut replaced = prepare(1, &mut preparation);
        assert_eq!((preparation.reads, preparation.indexes), (2, 2));
        assert!(!std::ptr::eq(second.font(), replaced.font()));
        assert_eq!(replaced.font().sample_headers[2].root_key, 72);

        drop(preparation);
        let same_bits = |a: &[f32], b: &[f32]| {
            a.iter()
                .map(|sample| sample.to_bits())
                .eq(b.iter().map(|sample| sample.to_bits()))
        };
        for (program, renderer) in [(0, &mut first), (1, &mut second)] {
            assert!(renderer.send(&change(1 - program)).is_err());
            let mut reference = Sf2Renderer::from_font(Arc::clone(&complete), 48_000);
            for message in [&change(program), &note] {
                renderer.send(message).unwrap();
                reference.send(message).unwrap();
            }
            let pcm = renderer.render_samples(4096);
            assert!(pcm.iter().any(|sample| sample.abs() > 0.001));
            assert!(same_bits(&pcm, &reference.render_samples(4096)));
        }
        let mut reference =
            Sf2Renderer::from_font(Arc::new(SoundFont::parse(&replacement).unwrap()), 48_000);
        for message in [&change(1), &note] {
            replaced.send(message).unwrap();
            reference.send(message).unwrap();
        }
        assert!(same_bits(
            &replaced.render_samples(4096),
            &reference.render_samples(4096)
        ));

        let mut preparation = StreamingBankPreparation::default();
        SoundFont::invalidate_shared(&path);
        let before = prepare(0, &mut preparation);
        SoundFont::invalidate_shared(&path);
        assert!(!std::ptr::eq(
            before.font(),
            prepare(0, &mut preparation).font()
        ));
        assert_eq!((preparation.reads, preparation.indexes), (2, 2));
        SoundFont::invalidate_shared(&path);
    }

    #[test]
    fn closed_score_uses_exact_key_coverage_and_all_matching_velocity_layers() {
        use super::super::{Admission, StreamingBankPreparation, sample_coverage};
        use crate::interpret::MidiMessage;
        use crate::sf2::Sf2Renderer;
        use sf2_builder::{Font, Sample, generators, range};

        let _cache = super::super::super::tests::take_cache_for_test();
        let directory = tempfile::tempdir().unwrap();
        let mut font = Font::new("Fixed-score SF3 trial");
        font.compressed = true;
        for index in 0..5 {
            font.add_sample(Sample::ogg(
                &format!("Tone {index}"),
                22_050,
                60,
                22_050,
                0,
                22_050,
                include_bytes!("../../../../tests/fixtures/sf3-tone-22050.ogg").to_vec(),
            ));
        }
        let instrument = font.add_instrument(
            "Velocity layers",
            [(0, 60, (0, 63)), (1, 60, (64, 127)), (3, 72, (0, 127))]
                .into_iter()
                .map(|(sample, key, (low, high))| {
                    vec![
                        (generators::SAMPLE_ID, sample),
                        (generators::KEY_RANGE, range(key, key) as i16),
                        (generators::VEL_RANGE, range(low, high) as i16),
                    ]
                })
                .collect(),
        );
        font.add_preset(
            "Split",
            0,
            0,
            vec![vec![(generators::INSTRUMENT, instrument as i16)]],
        );
        let bytes = font.bytes();
        let path = directory.path().join("fixed-score.sf3");
        std::fs::write(&path, &bytes).unwrap();
        let mut preparation = StreamingBankPreparation::default();
        let program = MidiMessage::ProgramChange {
            channel: 0,
            program: 0,
        };
        let note = |note, velocity| MidiMessage::NoteOn {
            channel: 0,
            note,
            velocity,
        };
        let prepare = |messages: &[&MidiMessage], preparation: &mut StreamingBankPreparation| {
            Sf2Renderer::new_fixed_score_streaming_in(
                48_000,
                &path,
                messages.iter().copied(),
                false,
                Default::default(),
                preparation,
            )
            .unwrap()
        };

        let low_note = note(60, 40);
        let high_note = note(72, 100);
        let mut left = prepare(&[&program, &low_note], &mut preparation);
        let mut right = prepare(&[&program, &high_note], &mut preparation);
        assert_eq!((preparation.reads, preparation.indexes), (1, 1));
        assert!(!std::ptr::eq(left.font(), right.font()));
        let again = prepare(&[&program, &low_note], &mut preparation);
        assert!(std::ptr::eq(left.font(), again.font()));

        let complete = Arc::new(SoundFont::parse(&bytes).unwrap());
        let point = |font: &SoundFont, sample: usize| {
            font.sample_bank
                .point(font.sample_headers[sample].start as usize + 1024)
                .to_bits()
        };
        assert_eq!(point(left.font(), 1), point(&complete, 1));
        assert_ne!(point(&complete, 1), 0);
        assert_eq!(point(left.font(), 2), point(&complete, 2));
        assert_eq!(point(left.font(), 3), 0);
        assert_eq!(point(right.font(), 0), 0);
        assert_eq!(point(right.font(), 3), point(&complete, 3));

        left.reset();
        let error = left.send(&high_note).unwrap_err();
        assert!(
            error.contains("note 72 requires streaming preparation"),
            "{error}"
        );
        assert_eq!(left.active_voices(), 0);
        for (renderer, event) in [(&mut left, note(60, 100)), (&mut right, high_note)] {
            let mut full = Sf2Renderer::from_font(Arc::clone(&complete), 48_000);
            for message in [&program, &event] {
                renderer.send(message).unwrap();
                full.send(message).unwrap();
            }
            let actual = renderer.render_samples(4096);
            assert!(actual.iter().any(|value| value.abs() > 0.001));
            assert!(
                actual
                    .into_iter()
                    .map(f32::to_bits)
                    .eq(full.render_samples(4096).into_iter().map(f32::to_bits))
            );
        }

        // Program changes after a note make reduced chase ambiguous, even
        // when this particular change selects the initial program again.
        let mut fallback = prepare(&[&program, &low_note, &program], &mut preparation);
        fallback.send(&note(72, 100)).unwrap();
        assert_eq!(point(fallback.font(), 3), point(&complete, 3));
        let mut arbitrary = Sf2Renderer::new_streaming_in(
            48_000,
            &path,
            [&program, &low_note],
            false,
            Default::default(),
            &mut preparation,
        )
        .unwrap();
        arbitrary.send(&note(72, 100)).unwrap();
        assert!(std::ptr::eq(fallback.font(), arbitrary.font()));

        let bank14 = MidiMessage::ControlChange14 {
            channel: 0,
            controller: 0,
            value: 0,
        };
        let reset = MidiMessage::ControlChange {
            channel: 0,
            controller: 121,
            value: 0,
        };
        for events in [
            [&bank14, &program, &low_note].as_slice(),
            [&program, &low_note, &reset].as_slice(),
            [&reset, &program, &low_note].as_slice(),
            &[],
        ] {
            let mut renderer = prepare(events, &mut preparation);
            renderer.send(&note(72, 100)).unwrap();
            assert!(std::ptr::eq(renderer.font(), arbitrary.font()));
        }
        let drum_note = MidiMessage::NoteOn {
            channel: 9,
            note: 36,
            velocity: 100,
        };
        let mut drums = Sf2Renderer::new_fixed_score_streaming_in(
            48_000,
            &path,
            [&program, &low_note, &drum_note],
            true,
            Default::default(),
            &mut preparation,
        )
        .unwrap();
        drums.send(&note(72, 100)).unwrap();
        assert!(std::ptr::eq(drums.font(), arbitrary.font()));
        for event in [
            MidiMessage::ControlChange {
                channel: 0,
                controller: 128,
                value: 0,
            },
            MidiMessage::ControlChange14 {
                channel: 0,
                controller: 128,
                value: 0,
            },
        ] {
            let error = Sf2Renderer::new_fixed_score_streaming_in(
                48_000,
                &path,
                [&program, &event, &low_note],
                false,
                Default::default(),
                &mut preparation,
            )
            .err()
            .expect("invalid controller must be refused by the planner");
            assert!(error.contains("controller 128"), "{error}");
            assert!(arbitrary.send(&event).is_err());
        }

        let mut malformed = SoundFont::parse(&bytes).unwrap();
        let whole = Admission {
            programs: vec![true],
            keys: None,
        };
        let fixed = Admission {
            programs: vec![true],
            keys: Some(vec![1_u128 << 60]),
        };
        let expected = sample_coverage(&malformed, &whole);
        let zone = &mut malformed.presets[0].zones[0];
        zone.sample_mode = SampleMode::Continuous;
        zone.loop_start = 0;
        zone.loop_end = 0;
        assert_eq!(sample_coverage(&malformed, &fixed), expected);
        let zone = &mut malformed.presets[0].zones[0];
        zone.loop_start = zone.start;
        zone.loop_end = zone.end;
        zone.coarse_tune = i16::MAX;
        assert_eq!(sample_coverage(&malformed, &fixed), expected);

        // A resident full bank bypasses the sample planner, but malformed
        // messages must still fail before playback starts.
        SoundFont::load_shared(&path).unwrap();
        for (event, diagnostic) in [
            (note(128, 100), "key 128"),
            (
                MidiMessage::ControlChange {
                    channel: 0,
                    controller: 128,
                    value: 0,
                },
                "controller 128",
            ),
        ] {
            let error = Sf2Renderer::new_fixed_score_streaming_in(
                48_000,
                &path,
                [&event],
                false,
                Default::default(),
                &mut preparation,
            )
            .err()
            .expect("invalid fixed-score message must be refused on a warm complete bank");
            assert!(error.contains(diagnostic), "{error}");
            assert!(arbitrary.send(&event).is_err());
        }
        SoundFont::invalidate_shared(&path);
    }

    #[test]
    fn closed_score_refuses_a_required_truncated_stream_during_preparation() {
        use super::super::StreamingBankPreparation;
        use crate::interpret::MidiMessage;
        use crate::sf2::Sf2Renderer;
        use sf2_builder::{Font, Sample};

        let _cache = super::super::super::tests::take_cache_for_test();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("truncated.sf3");
        let mut font = Font::new("Truncated stream");
        font.compressed = true;
        let mut ogg = include_bytes!("../../../../tests/fixtures/sf3-tone-22050.ogg").to_vec();
        ogg.pop();
        font.single_preset(
            Sample::ogg("Required tone", 22_050, 60, 22_050, 0, 22_050, ogg),
            0,
            127,
        );
        let bytes = font.bytes();
        std::fs::write(&path, &bytes).unwrap();
        let note = MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 100,
        };
        let error = Sf2Renderer::new_fixed_score_streaming_in(
            48_000,
            &path,
            [&note],
            false,
            Default::default(),
            &mut StreamingBankPreparation::default(),
        )
        .err()
        .expect("truncated source must fail before rendering");
        assert!(error.contains("Required tone"), "{error}");
        assert!(SoundFont::parse(&bytes).is_err());
    }

    #[test]
    fn streaming_uses_the_exact_prepared_bank_in_either_resident_slot() {
        use super::super::{PreparedLookup, remember_prepared, reuse_prepared};
        use crate::interpret::MidiMessage;
        use crate::sf2::Sf2Renderer;

        let _cache = super::super::super::tests::take_cache_for_test();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("two-preparations.sf3");
        let bytes = ogg_bank();
        std::fs::write(&path, &bytes).unwrap();
        let make_font = || {
            let mut font = SoundFont::parse(&bytes).unwrap();
            font.presets.push(Preset {
                name: "Second program".into(),
                bank: 0,
                program: 1,
                zones: font.presets[0].zones.clone(),
                notes: Arc::clone(&font.presets[0].notes),
            });
            Arc::new(font)
        };
        let first = make_font();
        let second = make_font();
        let key = cache_key(&path);
        let identity = file_identity(&key).unwrap();
        let epoch = bank_cache_epoch();
        remember_prepared(key.clone(), identity, &[true, false], None, &first, epoch);
        remember_prepared(key.clone(), identity, &[false, true], None, &second, epoch);

        let change = |program| MidiMessage::ProgramChange {
            channel: 0,
            program,
        };
        let note = MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 100,
        };
        let mut older = Sf2Renderer::new_streaming(44_100, &path, [&change(0)], false).unwrap();
        assert!(std::ptr::eq(older.font(), &*first));
        older.reset();
        assert!(older.send(&change(1)).is_err());
        older.send(&note).unwrap();
        let mut newer = Sf2Renderer::new_streaming(44_100, &path, [&change(1)], false).unwrap();
        assert!(std::ptr::eq(newer.font(), &*second));
        newer.reset();
        assert!(newer.send(&note).is_err());
        newer.send(&change(1)).unwrap();
        newer.send(&note).unwrap();
        let lookup = |admitted: Vec<bool>| {
            reuse_prepared(&BankFile::open(&path).unwrap(), &|_| {
                Ok(Admission {
                    programs: admitted.clone(),
                    keys: None,
                })
            })
            .unwrap()
        };
        assert!(matches!(lookup(vec![true, true]), PreparedLookup::Miss(_)));

        SoundFont::invalidate_shared(&path);
        assert!(matches!(lookup(vec![true, false]), PreparedLookup::Miss(_)));
        remember_prepared(key, identity, &[true, false], None, &first, epoch);
        assert!(matches!(lookup(vec![true, false]), PreparedLookup::Miss(_)));

        remember_prepared(
            cache_key(&path),
            file_identity(&path).unwrap(),
            &[true, false],
            None,
            &first,
            bank_cache_epoch(),
        );
        std::fs::write(&path, b"replacement bank").unwrap();
        assert!(matches!(lookup(vec![true, false]), PreparedLookup::Miss(_)));
        SoundFont::invalidate_shared(&path);
    }

    #[test]
    fn bounded_full_fallback_refuses_raw_expansion_and_accepts_exact_capacity() {
        let bytes = include_bytes!("../../../../tests/fixtures/minimal-test.sf2");
        let full = SoundFont::parse(bytes).unwrap();
        let size = full.sample_bank.frames() * size_of::<i16>();
        assert!(matches!(SoundFont::parse_prepared_fallback(bytes, size-1),
            Err(Error::PreparationLimit { limit }) if limit == size-1));
        let bounded = SoundFont::parse_prepared_fallback(bytes, size).unwrap();
        for frame in 0..full.sample_bank.frames() {
            assert_eq!(
                bounded.sample_bank.point(frame),
                full.sample_bank.point(frame)
            );
        }
    }

    #[test]
    fn bounded_full_fallback_refuses_actual_compressed_pcm_expansion() {
        let bytes = ogg_bank();
        assert!(SoundFont::parse(&bytes).unwrap().sample_bank.frames() > 64);
        assert!(matches!(
            SoundFont::parse_prepared_fallback(&bytes, 128),
            Err(Error::PreparationLimit { limit: 128 })
        ));
    }

    #[test]
    fn indexed_logical_limit_refusal_is_typed_before_waveform_allocation() {
        let bytes = ogg_bank();
        let raw = RawBank::parse(&bytes).unwrap();
        let result = super::super::index(
            &raw,
            &bytes,
            crate::render_parallel::RenderWorkerOptions::default(),
            2,
        );
        assert!(matches!(
            result,
            Err(super::super::IndexFailure::LogicalLimit { limit: 2 })
        ));
    }
}
