use super::*;

fn blank<T: Default + Copy>(len: usize) -> Result<Vec<T>, String> {
    let mut data = Vec::new();
    data.try_reserve_exact(len)
        .map_err(|_| "contribution plane exceeds available memory")?;
    data.resize(len, T::default());
    Ok(data)
}

struct Groups<'a> {
    map: &'a ContributionMap,
    by_clip: BTreeMap<ClipId, usize>,
    indices: BTreeMap<ContributionOwner, usize>,
    planes: Vec<Contribution>,
}

impl Groups<'_> {
    fn group(&mut self, owner: ContributionOwner) -> usize {
        *self.indices.entry(owner.clone()).or_insert_with(|| {
            let slot = self.planes.len();
            self.planes.push(Contribution {
                owner,
                edges: Vec::new(),
                samples: Vec::new(),
            });
            slot
        })
    }

    fn bind(
        &mut self,
        edge: &oc_dsl::authored::lowering::contributions::Edge,
    ) -> Result<usize, String> {
        let index = match self.map.owner(edge).ok_or("unowned contribution")? {
            MixOwner::Bus(bus) => self.group(ContributionOwner::Bus(bus)),
            MixOwner::Main(source) | MixOwner::Additional { source, .. } => {
                let clip = self.map.sources()[source].clip;
                if let Some(&slot) = self.by_clip.get(&clip) {
                    slot
                } else {
                    let rows = self
                        .map
                        .owners(clip)
                        .ok_or("missing active contribution rows")?;
                    let owner = match rows.len() {
                        0 => return Err("missing active contribution row".into()),
                        1 => ContributionOwner::Row(*rows.first().unwrap()),
                        _ => ContributionOwner::Shared(rows.iter().copied().collect()),
                    };
                    let slot = self.group(owner);
                    self.by_clip.insert(clip, slot);
                    slot
                }
            }
        };
        self.planes[index].edges.push(edge.id);
        Ok(index)
    }
}

impl Capture {
    /// The only caller passes the score and map from the same fresh lowering.
    /// The public API never accepts a user-provided pairing.
    pub(crate) fn plan(
        score: &Project,
        map: &ContributionMap,
        budget: usize,
        cancel: Option<CancelToken>,
    ) -> Result<Self, String> {
        let mut groups = Groups {
            map,
            by_clip: BTreeMap::new(),
            indices: BTreeMap::new(),
            planes: Vec::new(),
        };
        let mut direct = vec![None; score.tracks.len()];
        let mut buses = HashMap::<String, BTreeMap<usize, Terminal>>::new();
        let sum = map
            .stages()
            .iter()
            .position(|stage| *stage == Stage::MasterSum);
        let mut helper = sum.map(|i| MasterSum {
            name: score.buses[i].name.clone(),
            inputs: HashMap::new(),
            sends: HashMap::new(),
            replay: Vec::new(),
            checked: false,
        });
        for edge in map.edges() {
            match (edge.id, edge.target) {
                (EdgeId::Output { source }, Target::Master) => {
                    let owner = groups.bind(edge)?;
                    if direct[source].replace(owner).is_some() {
                        return Err("duplicate direct contribution".into());
                    }
                }
                (EdgeId::Route { bus, route }, Target::Master) => {
                    let terminal = match map.stages()[bus] {
                        Stage::MasterSum => Terminal::Helper,
                        Stage::Sink => Terminal::Sink,
                        _ => Terminal::Owner(groups.bind(edge)?),
                    };
                    let routes = buses.entry(score.buses[bus].name.clone()).or_default();
                    if routes.insert(route, terminal).is_some() {
                        return Err("duplicate terminal bus route".into());
                    }
                }
                (EdgeId::Send { source, send }, Target::Bus(bus)) if Some(bus) == sum => {
                    let slot = groups.bind(edge)?;
                    let helper = helper.as_mut().ok_or("missing contribution helper")?;
                    let route = &score.tracks[source].mix.sends[send];
                    let key = (source, route.pre_fader, route.pan.to_bits());
                    let (owner, amount) = helper.inputs.entry(key).or_insert((slot, 0.0));
                    if *owner != slot {
                        return Err("ambiguous master send owner".into());
                    }
                    *amount += route.amount;
                }
                (_, Target::Master) => return Err("unsupported master edge".into()),
                (_, Target::Bus(bus)) if Some(bus) == sum => {
                    return Err("unexpected master helper input".into());
                }
                _ => {}
            }
        }

        // Include graph track, bus and auxiliary buffers in the admission
        // estimate, plus the returned master, ordered reference and f64 norm.
        let aux = score
            .tracks
            .iter()
            .flat_map(|t| &t.mix.sends)
            .filter(|s| s.source.is_some())
            .count();
        // PreparedGraph reserves two full route buffers for any bus,
        // one send buffer for non-aux sends (including the main bus output),
        // and a named stereo key for each live detector. Authored lowering
        // routes all detector inputs through buses.
        let has_sends = score.tracks.iter().any(|track| {
            track
                .mix
                .output
                .as_deref()
                .is_some_and(|name| name != "master")
                || track.mix.sends.iter().any(|s| s.source.is_none())
        });
        let keys = map
            .edges()
            .iter()
            .filter(|edge| matches!(edge.id, EdgeId::Sidechain { .. }))
            .count();
        let estimated_planes = [
            2 * usize::from(!score.buses.is_empty()),
            usize::from(has_sends),
            keys,
            score.tracks.len(),
            score.buses.len(),
            aux,
            groups.planes.len(),
            usize::from(helper.is_some()),
            4,
        ]
        .into_iter()
        .try_fold(0usize, usize::checked_add)
        .ok_or("contribution count overflow")?;
        Ok(Self {
            planes: groups.planes,
            direct,
            buses,
            helper,
            budget,
            estimated_planes,
            cancel,
            reference: Vec::new(),
            magnitude: Vec::new(),
            terms: 0,
            error: None,
            verified: false,
        })
    }

    pub(crate) fn admit(&self, frames: usize) -> Result<usize, String> {
        self.admit_with_delays(frames, 0)
    }

    fn admit_with_delays(&self, frames: usize, delay_samples: usize) -> Result<usize, String> {
        let bytes = frames
            .checked_mul(2)
            .and_then(|n| n.checked_mul(self.estimated_planes))
            .and_then(|n| n.checked_add(delay_samples))
            .and_then(|n| n.checked_mul(size_of::<f32>()))
            .ok_or("contribution PCM size overflow")?;
        if bytes > self.budget {
            return Err(format!(
                "contribution PCM estimate {bytes} exceeds budget {}",
                self.budget
            ));
        }
        Ok(bytes)
    }

    pub(crate) fn prepare(
        &mut self,
        graph: &mut AudioGraph,
        render_frames: usize,
        output_frames: usize,
    ) -> Result<(), String> {
        let delays = |graph: &AudioGraph| {
            graph
                .direct_delays
                .iter()
                .chain(graph.send_delays.values())
                .chain(graph.aux_send_delays.values())
                .chain(graph.bus_route_delays.values())
                .try_fold(0usize, |n, delay| n.checked_add(delay.buffer.len()))
                .ok_or("contribution delay size overflow")
        };
        self.admit_with_delays(render_frames, delays(graph)?)?;
        if crate::render_cancel::stopped(self.cancel.as_ref()) {
            return Err(crate::render_cancel::cancelled());
        }
        // Bind the taps only after device preparation refreshes the PDC plan.
        // Never silently truncate a changed horizon or resize a live graph.
        let latency = (
            graph.pre_master_latency_samples(),
            graph.master_chain.latency_samples(),
        );
        graph
            .prepare_capture(render_frames)
            .map_err(|error| error.to_string())?;
        if latency
            != (
                graph.pre_master_latency_samples(),
                graph.master_chain.latency_samples(),
            )
        {
            return Err("contribution latency changed during preparation".into());
        }
        self.admit_with_delays(render_frames, delays(graph)?)?;
        if graph.routing.len() != self.direct.len() || output_frames > render_frames {
            return Err("contribution score and graph disagree".into());
        }
        let len = output_frames
            .checked_mul(2)
            .ok_or("contribution frame overflow")?;
        for (i, track) in graph.routing.iter().enumerate() {
            if track.direct_to_master != self.direct[i].is_some() {
                return Err("unexpected track output in contribution graph".into());
            }
        }
        for (name, routes) in &self.buses {
            let bus = graph.bus_chains.get(name).ok_or("missing terminal bus")?;
            if routes
                .keys()
                .any(|&index| bus.routes.get(index).is_none_or(|r| r != "master"))
            {
                return Err("terminal bus route changed".into());
            }
        }
        if let Some(helper) = &mut self.helper {
            helper.prepare(graph)?;
            helper.replay = blank(len)?;
        }
        // The cold graph skips settled mute gates, including the synthetic
        // sink. A zero-valued signal on a live route still requires a tap.
        for (index, track) in graph.routing.iter().enumerate() {
            if track.mute {
                self.direct[index] = None;
            }
        }
        self.buses.retain(|name, _| graph.bus_chains[name].audible);
        self.reference = blank(len)?;
        self.magnitude = blank(len)?;
        for plane in &mut self.planes {
            if crate::render_cancel::stopped(self.cancel.as_ref()) {
                return Err(crate::render_cancel::cancelled());
            }
            plane.samples = blank(len)?;
        }
        Ok(())
    }
}

impl MasterSum {
    fn prepare(&mut self, graph: &AudioGraph) -> Result<(), String> {
        let bus = graph
            .bus_chains
            .get(&self.name)
            .ok_or("missing master helper")?;
        if !bus.audible
            || bus.gain != 1.0
            || !bus.chain.effects.is_empty()
            || bus.routes != ["master"]
        {
            return Err("master helper must be an unprocessed unity route".into());
        }
        let output_delay = graph
            .bus_route_delays
            .get(&(self.name.clone(), "master".into()))
            .map_or(0, |d| d.buffer.len());
        for (source, track) in graph.routing.iter().enumerate() {
            for (index, send) in track.sends.iter().enumerate() {
                if send.bus != self.name {
                    continue;
                }
                let input = (source, send.pre_fader, send.pan.to_bits());
                let (slot, amount) = self
                    .inputs
                    .remove(&input)
                    .ok_or("unexpected master helper send")?;
                if amount != send.amount {
                    return Err("master helper send gain changed".into());
                }
                let key = (source, index);
                let shift = graph
                    .send_delays
                    .get(&key)
                    .map_or(0, |d| d.buffer.len())
                    .checked_add(output_delay)
                    .ok_or("master helper delay overflow")?;
                if !track.mute {
                    self.sends.insert(key, Some((slot, shift)));
                }
            }
        }
        if !self.inputs.is_empty() {
            return Err("missing master helper send".into());
        }
        Ok(())
    }
}
