//! Guard the audio configuration and plug-in inventory across an inspection.
use oc_host::PluginInventoryPermit;

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeProof {
    pub(crate) sample_rate: u32,
    pub(crate) inventory: Option<u64>,
}

impl NativeProof {
    pub(crate) fn current(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            inventory: oc_host::published_scan_snapshot().map(|snapshot| snapshot.generation),
        }
    }

    pub(crate) fn admit(
        &self,
        sample_rate: u32,
    ) -> Result<Option<PluginInventoryPermit>, &'static str> {
        const CHANGED: &str = "The plug-in input inventory changed. Inspect the detector again.";
        if *self != Self::current(sample_rate) {
            return Err(CHANGED);
        }
        self.inventory
            .map(|stamp| oc_host::pin_plugin_inventory_generation(stamp).ok_or(CHANGED))
            .transpose()
    }
}

#[derive(PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DetectorInventory {
    pub(super) revision: u64,
    pub(super) proof: NativeProof,
    pub(super) labels: Vec<String>,
}

impl DetectorInventory {
    pub(super) fn check(&self, index: u32, expected: Option<&Self>) -> Result<(), String> {
        if expected.is_some_and(|previous| previous != self) {
            return Err("The plug-in input inventory changed. Inspect the detector again.".into());
        }
        if self.labels.get(index as usize).is_none() {
            return Err("The effect does not declare the selected key input.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidechain_menu_rejects_reordered_ports_and_stale_audio_configuration() {
        let inventory = |rate, labels: [&str; 2]| DetectorInventory {
            revision: 1,
            proof: NativeProof {
                sample_rate: rate,
                inventory: Some(3),
            },
            labels: labels.map(String::from).into(),
        };
        let first = inventory(48000, ["A", "B"]);
        first.check(1, Some(&first)).unwrap();
        assert!(first.check(2, None).is_err());
        for next in [inventory(48000, ["B", "A"]), inventory(44100, ["A", "B"])] {
            assert!(next.check(0, Some(&first)).is_err());
        }
    }
}
