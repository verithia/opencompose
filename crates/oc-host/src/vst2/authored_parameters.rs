//! Checked static VST2 authoring, separate from realtime convenience setters.
use super::*;
use crate::preset_parameters::{
    AuthoredParameter, AuthoredParameterOwner, ParameterApplyError, ParameterErrorKind,
    ParameterWriteDomain, PreparedParameterValue, ResolvedParameter,
};
use oc_audio::{PreparedParameterError, PreparedParameterHandle};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

#[derive(Clone, Debug)]
/// Identity of an authored VST2 parameter.
pub struct Vst2AuthoredParameterKey {
    index: i32,
    authority: Arc<()>,
}
impl PartialEq for Vst2AuthoredParameterKey {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && Arc::ptr_eq(&self.authority, &other.authority)
    }
}
impl Eq for Vst2AuthoredParameterKey {}
impl Hash for Vst2AuthoredParameterKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.index.hash(state);
        Arc::as_ptr(&self.authority).hash(state);
    }
}

/// VST2 has no standard static read-only bit: automation eligibility is not
/// writability. Every native index is writable when setParameter is present.
pub struct Vst2AuthoredParameterOwner<'a> {
    instance: &'a mut Vst2Instance,
    identity: Arc<()>,
    names: ParameterNames,
    inventory: ParameterInventory,
    insert_overrides: Option<PreparedInsertOverrides>,
}

#[derive(Clone, Copy)]
struct ParameterInventory {
    count: i32,
    setter: Option<abi::SetParameterProc>,
    dispatcher: abi::DispatcherProc,
    revision: u64,
}

impl ParameterInventory {
    /// Check the cached identities without calling the device or rebuilding its inventory.
    fn check(self, instance: &Vst2Instance) -> Result<(), ParameterErrorKind> {
        if instance.host.has_io_changed()
            || instance
                .host
                .authored_inventory_revision
                .load(Ordering::Acquire)
                != self.revision
        {
            return Err(ParameterErrorKind::InventoryChanged);
        }
        // SAFETY: The caller has checked callback admission on this retained instance.
        let descriptor = unsafe { &*instance.effect };
        let setter = descriptor.set_parameter;
        if self.setter.is_some() && setter.is_none() {
            return Err(ParameterErrorKind::MissingCallback);
        }
        let dispatcher = descriptor
            .dispatcher
            .ok_or(ParameterErrorKind::MissingCallback)?;
        if descriptor.num_params != self.count
            || setter.map(|setter| setter as usize) != self.setter.map(|setter| setter as usize)
            || dispatcher as usize != self.dispatcher as usize
        {
            return Err(ParameterErrorKind::InventoryChanged);
        }
        Ok(())
    }
}

struct InsertOverride {
    handle: PreparedParameterHandle,
    value: Option<f32>,
}

/// Baseline of an insert's explicit controls, in authored write order. Live
/// mixer edits can add a slot without resolving a new handle or growing scratch.
pub(super) struct PreparedInsertOverrides {
    inventory: ParameterInventory,
    slots: Vec<InsertOverride>,
    order: Vec<usize>,
}

impl PreparedInsertOverrides {
    fn new(
        instance: &Vst2Instance,
        inventory: ParameterInventory,
    ) -> Result<Self, ParameterErrorKind> {
        let slots = (0..inventory.count)
            .map(|index| {
                let handle = instance
                    .bind_prepared_index(index)
                    .ok_or(ParameterErrorKind::InventoryChanged)?;
                Ok(InsertOverride {
                    handle,
                    value: None,
                })
            })
            .collect::<Result<Vec<_>, ParameterErrorKind>>()?;
        Ok(Self {
            inventory,
            order: Vec::with_capacity(slots.len()),
            slots,
        })
    }

    fn record(&mut self, index: usize, value: f32) {
        let slot = &mut self.slots[index];
        if slot.value.replace(value).is_none() {
            self.order.push(index);
        }
    }
}

impl Vst2Instance {
    /// Apply explicit insert overrides against the current parameter inventory.
    /// The latency probe deactivates and reactivates the device. Rebind after
    /// that transition so a device which resets its controls receives the same
    /// authored values, even when the first value is exactly zero.
    pub fn prepare_insert_controls(
        &mut self,
        params: &[(String, f64)],
        probe: bool,
        transport: Option<&PluginTransport>,
    ) -> Result<(), String> {
        let assignments: Vec<_> = params
            .iter()
            .map(|(name, value)| AuthoredParameter {
                name,
                value: *value,
                domain: ParameterWriteDomain::Normalized,
            })
            .collect();
        self.prepare_block_buffers(self.max_block_frames as usize)
            .map_err(|error| format!("VST2 insert preparation failed: {error:?}"))?;
        // Detach the old baseline while the stopped probe resets the device.
        // The final checked batch binds against the post-probe inventory.
        let previous = self.insert_overrides.take();
        let result = (|| {
            if probe {
                self.apply_insert_assignments(&assignments, false)
                    .map_err(insert_control_error)?;
                self.prepare_restored_insert(transport)?;
            }
            self.insert_overrides = self
                .apply_insert_assignments(&assignments, true)
                .map_err(insert_control_error)?;
            Ok(())
        })();
        if result.is_err() {
            self.insert_overrides = previous;
        }
        result
    }

    fn apply_insert_assignments(
        &mut self,
        assignments: &[AuthoredParameter<'_>],
        retain: bool,
    ) -> Result<Option<PreparedInsertOverrides>, ParameterApplyError> {
        if assignments.is_empty() {
            return Ok(None);
        }
        let inventory_error = |kind| ParameterApplyError {
            format: crate::PluginFormat::Vst2,
            parameter: "<inventory>".into(),
            kind,
        };
        let mut owner = self.authored_parameter_owner().map_err(inventory_error)?;
        if retain {
            owner.insert_overrides = Some(
                PreparedInsertOverrides::new(owner.instance, owner.inventory)
                    .map_err(inventory_error)?,
            );
        }
        owner.apply_authored_parameters(assignments)?;
        Ok(owner.insert_overrides)
    }

    pub(super) fn restore_insert_overrides(&mut self) -> Result<(), Vst2ProcessError> {
        if let Some(overrides) = &self.insert_overrides {
            self.host.set_time(None);
            for &index in &overrides.order {
                let slot = &overrides.slots[index];
                self.write_insert_override(
                    overrides.inventory,
                    slot.handle,
                    slot.value.expect("recorded override"),
                )?;
            }
        }
        Ok(())
    }

    /// A live mixer edit replaces the baseline without asking the processing
    /// callback to allocate or acquire parameter identities.
    pub(crate) fn set_live_parameter_by_name(&mut self, name: &str, value: f64) -> bool {
        if self.insert_overrides.is_none() {
            return self.set_param_by_name(name, value);
        }
        if !value.is_finite() || self.process_error.is_some() {
            return false;
        }
        let Some(index) = self.param_index(name).map(|index| index as usize) else {
            return false;
        };
        let overrides = self.insert_overrides.as_ref().unwrap();
        let Some(slot) = overrides.slots.get(index) else {
            return false;
        };
        let value = value.clamp(0.0, 1.0) as f32;
        if let Err(error) = self.write_insert_override(overrides.inventory, slot.handle, value) {
            self.note_process_error(error);
            return false;
        }
        self.insert_overrides.as_mut().unwrap().record(index, value);
        true
    }

    fn write_insert_override(
        &self,
        inventory: ParameterInventory,
        handle: PreparedParameterHandle,
        value: f32,
    ) -> Result<(), Vst2ProcessError> {
        let invalid = Vst2ProcessError::PreparedParameter(PreparedParameterError::Invalidated);
        self.check_callback_route()?;
        inventory.check(self).map_err(|_| invalid)?;
        let index = self
            .resolve_prepared_index(handle)
            .map_err(Vst2ProcessError::PreparedParameter)?;
        let setter = inventory.setter.ok_or(invalid)?;
        self.write_parameter_callback(setter, index, value);
        self.check_callback_route()?;
        inventory.check(self).map_err(|_| invalid)?;
        self.host.store_value(index, value);
        Ok(())
    }

    /// Borrow the authored parameter owner.
    pub fn authored_parameter_owner(
        &mut self,
    ) -> Result<Vst2AuthoredParameterOwner<'_>, ParameterErrorKind> {
        Vst2AuthoredParameterOwner::new(self)
    }
    pub(super) fn claimed_parameter_owner(
        &mut self,
    ) -> Result<Vst2AuthoredParameterOwner<'_>, ParameterErrorKind> {
        Vst2AuthoredParameterOwner::new_with_requirement(self, SetterRequirement::Optional)
    }
}
#[derive(Clone, Copy)]
enum SetterRequirement {
    Required,
    Optional,
}
impl<'a> Vst2AuthoredParameterOwner<'a> {
    fn new(instance: &'a mut Vst2Instance) -> Result<Self, ParameterErrorKind> {
        Self::new_with_requirement(instance, SetterRequirement::Required)
    }
    fn new_with_requirement(
        instance: &'a mut Vst2Instance,
        requirement: SetterRequirement,
    ) -> Result<Self, ParameterErrorKind> {
        instance
            .check_callback_route()
            .map_err(|error| ParameterErrorKind::Native {
                operation: "VST2 callback admission",
                source: Box::new(error),
            })?;
        // SAFETY: the loaded instance retains its AEffect through this exclusive
        // synchronous preparation; descriptor reads do not call the plugin.
        let descriptor = unsafe { &*instance.effect };
        let setter = descriptor.set_parameter;
        if matches!(requirement, SetterRequirement::Required) && setter.is_none() {
            return Err(ParameterErrorKind::MissingCallback);
        }
        let dispatcher = descriptor
            .dispatcher
            .ok_or(ParameterErrorKind::MissingCallback)?;
        let count = descriptor.num_params;
        if count < 0 || count != instance.num_params || count > MAX_REPORTED_PARAMS {
            return Err(ParameterErrorKind::InvalidMetadata);
        }
        let revision = instance
            .host
            .authored_inventory_revision
            .load(Ordering::Acquire);
        let mut owner = Self {
            instance,
            identity: Arc::new(()),
            names: ParameterNames::default(),
            inventory: ParameterInventory {
                count,
                setter,
                dispatcher,
                revision,
            },
            insert_overrides: None,
        };
        owner.check_parameter_authority()?;
        for index in 0..count {
            let name = owner.instance.parameter_name(index);
            owner.check_parameter_authority()?;
            owner.names.add(index, &name);
        }
        owner.check_parameter_authority()?;
        Ok(owner)
    }
    pub(super) fn apply_claimed_parameters(
        &mut self,
        rows: &[Vst2AuthoredInput],
    ) -> Result<(), crate::preset_parameters::ParameterApplyError> {
        use crate::preset_parameters::{OwnedAuthoredParameter, classify_host_parameter};
        let fail = |name: &str, kind| ParameterApplyError {
            format: crate::PluginFormat::Vst2,
            parameter: name.into(),
            kind,
        };
        let mut native = Vec::with_capacity(rows.len());
        for row in rows {
            self.check_parameter_authority()
                .map_err(|kind| fail(&row.name, kind))?;
            if classify_host_parameter(crate::PluginFormat::Vst2, &row.name)
                .map_err(|kind| fail(&row.name, kind))?
                .is_some()
            {
                return Err(fail(&row.name, ParameterErrorKind::ReservedNameCollision));
            }
            let matches_native = match self.resolve(&row.name) {
                Ok(_) => true,
                Err(ParameterErrorKind::Unknown) => false,
                Err(kind) => return Err(fail(&row.name, kind)),
            };
            match (matches_native, row.claim) {
                (true, Vst2AuthoredClaim::InstrumentOutputRouting) => {
                    return Err(fail(&row.name, ParameterErrorKind::Ambiguous));
                }
                (false, Vst2AuthoredClaim::NativeOnly) => {
                    return Err(fail(&row.name, ParameterErrorKind::Unknown));
                }
                (false, Vst2AuthoredClaim::InstrumentOutputRouting) => {}
                (true, Vst2AuthoredClaim::NativeOnly) => native.push(OwnedAuthoredParameter {
                    name: row.name.clone(),
                    value: row.native_value,
                    domain: row.domain,
                }),
            }
        }
        self.check_parameter_authority()
            .map_err(|kind| fail("<batch>", kind))?;
        if native.is_empty() {
            return Ok(());
        }
        if self.inventory.setter.is_none() {
            return Err(fail("<batch>", ParameterErrorKind::MissingCallback));
        }
        self.apply_owned_authored_parameters(&native)
    }
    fn bound_index(&self, key: &Vst2AuthoredParameterKey) -> Result<i32, ParameterErrorKind> {
        if !Arc::ptr_eq(&key.authority, &self.identity)
            || !(0..self.inventory.count).contains(&key.index)
        {
            return Err(ParameterErrorKind::InventoryChanged);
        }
        Ok(key.index)
    }
    fn resolve(&self, name: &str) -> Result<i32, ParameterErrorKind> {
        self.names.resolve(name, self.inventory.count)
    }
}

/// Static controls and automation share the same collision rules. Record
/// only uniqueness, so even an inventory full of duplicate titles is linear.
#[derive(Default)]
struct ParameterNames {
    names: HashMap<String, Option<i32>>,
    compact_names: HashMap<String, Option<i32>>,
}
impl ParameterNames {
    fn add(&mut self, index: i32, name: &str) {
        for (names, key) in [
            (&mut self.names, name.trim().to_ascii_lowercase()),
            (
                &mut self.compact_names,
                normalized_param_chars(name).collect::<String>(),
            ),
        ] {
            if !key.is_empty() {
                names
                    .entry(key)
                    .and_modify(|id| *id = None)
                    .or_insert(Some(index));
            }
        }
    }
    fn resolve(&self, name: &str, count: i32) -> Result<i32, ParameterErrorKind> {
        // Union explicit #index with exact and existing compacted-name aliases.
        // Neither index spelling nor an exact match may override a collision.
        let mut candidate =
            literal_parameter_index(name.trim()).filter(|index| (0..count).contains(index));
        let exact = name.trim().to_ascii_lowercase();
        let compact = normalized_param_chars(name).collect::<String>();
        for (names, key) in [(&self.names, &exact), (&self.compact_names, &compact)] {
            if key.is_empty() {
                continue;
            }
            if let Some(found) = names.get(key) {
                let index = found.ok_or(ParameterErrorKind::Ambiguous)?;
                if candidate.is_some_and(|existing| existing != index) {
                    return Err(ParameterErrorKind::Ambiguous);
                }
                candidate = Some(index);
            }
        }
        candidate.ok_or(ParameterErrorKind::Unknown)
    }
}

fn insert_control_error(error: ParameterApplyError) -> String {
    match error.kind {
        ParameterErrorKind::Unknown | ParameterErrorKind::Ambiguous => {
            format!("{error}. Use ocp plugin-params to choose a unique name or #index.")
        }
        _ => error.to_string(),
    }
}

pub(crate) fn validate_targets<'a>(
    titles: impl ExactSizeIterator<Item = &'a str>,
    targets: &[&str],
) -> Result<(), String> {
    if targets.is_empty() {
        return Ok(());
    }
    let count = i32::try_from(titles.len()).map_err(|_| "Invalid VST2 parameter count")?;
    let mut inventory = ParameterNames::default();
    for (index, title) in titles.enumerate() {
        inventory.add(index as i32, title);
    }
    for &target in targets {
        inventory.resolve(target, count).map_err(|kind| {
            let error = ParameterApplyError {
                format: crate::PluginFormat::Vst2,
                parameter: target.into(),
                kind,
            };
            insert_control_error(error)
        })?;
    }
    Ok(())
}
impl AuthoredParameterOwner for Vst2AuthoredParameterOwner<'_> {
    type Key = Vst2AuthoredParameterKey;
    fn parameter_format(&self) -> crate::PluginFormat {
        crate::PluginFormat::Vst2
    }
    fn check_parameter_authority(&mut self) -> Result<(), ParameterErrorKind> {
        self.instance
            .check_callback_route()
            .map_err(|error| ParameterErrorKind::Native {
                operation: "VST2 callback admission",
                source: Box::new(error),
            })?;
        if let Some(error) = self.instance.process_error {
            return Err(ParameterErrorKind::Native {
                operation: "VST2 prepared instance",
                source: Box::new(error),
            });
        }
        self.inventory.check(self.instance)
    }
    fn resolve_authored_parameter(
        &mut self,
        name: &str,
    ) -> Result<ResolvedParameter<Self::Key>, ParameterErrorKind> {
        self.check_parameter_authority()?;
        let index = self.resolve(name)?;
        Ok(ResolvedParameter {
            key: Vst2AuthoredParameterKey {
                index,
                authority: Arc::clone(&self.identity),
            },
            writable: true,
            plain_range: None,
        })
    }
    fn prepare_bound_value(
        &mut self,
        key: &Self::Key,
        value: f64,
        domain: ParameterWriteDomain,
    ) -> Result<PreparedParameterValue, ParameterErrorKind> {
        self.check_parameter_authority()?;
        self.bound_index(key)?;
        if domain != ParameterWriteDomain::Normalized {
            return Err(ParameterErrorKind::UnsupportedDomain);
        }
        let native = checked_normalized_value(value)?;
        Ok(PreparedParameterValue {
            value: f64::from(native),
            domain,
        })
    }
    fn write_bound_parameter(
        &mut self,
        key: &Self::Key,
        value: f64,
        domain: ParameterWriteDomain,
    ) -> Result<(), ParameterErrorKind> {
        let prepared = self.prepare_bound_value(key, value, domain)?;
        let index = self.bound_index(key)?;
        let value = prepared.value as f32;
        // SAFETY: immediate numeric/authority validation established a live
        // native index and unchanged present callback on the exclusive
        // control owner. VST2's setter is void; success means actual invocation.
        // Its existing foreign-exception boundary is outside this adapter slice.
        self.instance.write_parameter_callback(
            self.inventory
                .setter
                .ok_or(ParameterErrorKind::MissingCallback)?,
            index,
            value,
        );
        self.check_parameter_authority()?;
        self.instance.host.store_value(index, value);
        if let Some(overrides) = &mut self.insert_overrides {
            overrides.record(index as usize, value);
        }
        Ok(())
    }
}

/// Pure normalized conversion shared by static preparation and numeric runtime points.
pub(super) fn checked_normalized_value(value: f64) -> Result<f32, ParameterErrorKind> {
    if !value.is_finite() {
        return Err(ParameterErrorKind::NonFinite);
    }
    if !(0.0..=1.0).contains(&value) {
        return Err(ParameterErrorKind::OutOfRange {
            value,
            min: 0.0,
            max: 1.0,
        });
    }
    let native = value as f32;
    if !native.is_finite() {
        return Err(ParameterErrorKind::Unrepresentable);
    }
    Ok(native)
}
pub(super) struct RuntimeBindings {
    pub indices: Vec<i32>,
    pub setter: Option<abi::SetParameterProc>,
    pub dispatcher: abi::DispatcherProc,
    pub count: i32,
}
pub(super) fn runtime_bindings(
    instance: &mut Vst2Instance,
    names: &[String],
) -> Result<RuntimeBindings, crate::preset_parameters::ParameterApplyError> {
    use crate::preset_parameters::classify_host_parameter;
    let fail = |name: &str, kind| ParameterApplyError {
        format: crate::PluginFormat::Vst2,
        parameter: name.into(),
        kind,
    };
    if names.is_empty() {
        instance.check_callback_route().map_err(|error| {
            fail(
                "<runtime>",
                ParameterErrorKind::Native {
                    operation: "VST2 runtime callback admission",
                    source: Box::new(error),
                },
            )
        })?;
        // SAFETY: UI preparation retains the healthy candidate and takes only
        // scalar/callback copies; no metadata borrow crosses a foreign call.
        let descriptor = unsafe { &*instance.effect };
        if descriptor.num_params != instance.num_params
            || !(0..=MAX_REPORTED_PARAMS).contains(&descriptor.num_params)
        {
            return Err(fail("<runtime>", ParameterErrorKind::InvalidMetadata));
        }
        return Ok(RuntimeBindings {
            indices: Vec::new(),
            setter: descriptor.set_parameter,
            dispatcher: descriptor
                .dispatcher
                .ok_or_else(|| fail("<runtime>", ParameterErrorKind::MissingCallback))?,
            count: descriptor.num_params,
        });
    }
    let mut owner =
        Vst2AuthoredParameterOwner::new(instance).map_err(|kind| fail("<runtime>", kind))?;
    let mut indices = Vec::with_capacity(names.len());
    for name in names {
        owner
            .check_parameter_authority()
            .map_err(|kind| fail(name, kind))?;
        if classify_host_parameter(crate::PluginFormat::Vst2, name)
            .map_err(|kind| fail(name, kind))?
            .is_some()
        {
            return Err(fail(name, ParameterErrorKind::ReservedNameCollision));
        }
        indices.push(owner.resolve(name).map_err(|kind| fail(name, kind))?);
    }
    owner
        .check_parameter_authority()
        .map_err(|kind| fail("<runtime>", kind))?;
    Ok(RuntimeBindings {
        indices,
        setter: owner.inventory.setter,
        dispatcher: owner.inventory.dispatcher,
        count: owner.inventory.count,
    })
}

#[cfg(test)]
mod tests;
