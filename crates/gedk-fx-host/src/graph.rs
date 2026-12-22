//! Multi-instance plug-in routing graph supporting serial chains, sidechain taps, shared transport,
//! and optional CCD-pinned zero-allocation parallel level-DAG execution.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::HostError;
use crate::plugin::LoadedPlugin;
use crate::scheduler::{
    AudioDagPool, CcdAffinity, CpuTopology, DEFAULT_VCACHE_AGGREGATE_THRESHOLD,
    DEFAULT_VCACHE_INSTANCE_THRESHOLD, ParallelConfig, ParallelPolicy, WorkingSetProfile,
};
use crate::types::{AudioPortInfo, HostEvent, PluginOutEvent, TransportInfo};

const MAX_OUT_EVENTS_PER_NODE: usize = 128;

/// Handle identifying one node inside a [`HostGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(pub usize);

/// Multi-bus audio processor hosted as a node inside [`HostGraph`].
pub trait MultiBusProcessor: Send {
    fn input_buses(&self) -> &[AudioPortInfo];
    fn output_buses(&self) -> &[AudioPortInfo];
    fn process_buses(
        &mut self,
        inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError>;

    /// Estimated per-instance working-set memory footprint in bytes (e.g. delay lines,
    /// convolution IRs, sample tables) used by [`ParallelPolicy::HeterogeneousCcd`].
    fn working_set_bytes(&self) -> usize {
        0
    }

    /// Preferred CCD placement affinity used by [`ParallelPolicy::HeterogeneousCcd`].
    fn ccd_affinity(&self) -> CcdAffinity {
        CcdAffinity::Auto
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BusEdge {
    from_node: usize,
    from_bus: usize,
    to_node: usize,
    to_bus: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IncomingEdge {
    from_node: usize,
    from_bus: usize,
    to_bus: usize,
}

struct LevelPlan {
    /// Distinct node indices belonging to this topological wavefront level.
    nodes: Vec<usize>,
    /// Partition of `nodes` across active CCD domains (`ccd_buckets[c]` executes only on CCD `c`).
    ccd_buckets: Vec<Vec<usize>>,
}

#[repr(align(64))]
struct GraphNode {
    processor: Box<dyn MultiBusProcessor>,
    in_bus_bufs: Vec<Vec<Vec<f32>>>,
    out_bus_bufs: Vec<Vec<Vec<f32>>>,
    prev_out_bus_bufs: Vec<Vec<Vec<f32>>>,
    in_edges: Vec<IncomingEdge>,
    pipelined_in_edges: Vec<IncomingEdge>,
    has_pipelined_out: bool,
    out_dirty_len: usize,
    prev_dirty_len: usize,
    ext_in_buses: Vec<usize>,
    pending_events: Vec<HostEvent>,
    out_events: Vec<PluginOutEvent>,
    last_error: Option<HostError>,
    ccd_affinity: CcdAffinity,
    working_set_bytes: usize,
}

/// Multi-instance audio routing engine hosting CLAP/VST3 plug-ins and custom multi-bus processors.
pub struct HostGraph {
    sample_rate: f64,
    max_block_size: usize,
    nodes: Vec<GraphNode>,
    edges: Vec<BusEdge>,
    pipelined_edges: Vec<BusEdge>,
    graph_inputs: Vec<(usize, usize)>,
    graph_output: Option<(usize, usize)>,
    topo_order: Vec<usize>,
    topo_levels: Vec<LevelPlan>,
    transport: TransportInfo,
    parallel_config: Option<ParallelConfig>,
    parallel_pool: Option<AudioDagPool>,
}

impl HostGraph {
    pub fn new(sample_rate: f64, max_block_size: usize) -> Self {
        Self {
            sample_rate: sample_rate.max(1.0),
            max_block_size: max_block_size.max(1),
            nodes: Vec::new(),
            edges: Vec::new(),
            pipelined_edges: Vec::new(),
            graph_inputs: Vec::new(),
            graph_output: None,
            topo_order: Vec::new(),
            topo_levels: Vec::new(),
            transport: TransportInfo::default(),
            parallel_config: None,
            parallel_pool: None,
        }
    }

    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    pub fn max_block_size(&self) -> usize {
        self.max_block_size
    }

    /// Enables CCD-aware multi-core parallel DAG execution with `config`.
    ///
    /// Passing [`ParallelPolicy::Sequential`] or `max_threads: Some(1)` disables worker spawning
    /// and executes inline on the calling audio thread with zero dispatch overhead.
    pub fn enable_parallel(&mut self, config: ParallelConfig) {
        self.enable_parallel_with_topology(config, CpuTopology::detect());
    }

    /// Enables CCD-aware multi-core parallel DAG execution using an explicit [`CpuTopology`].
    pub fn enable_parallel_with_topology(&mut self, config: ParallelConfig, topology: CpuTopology) {
        self.parallel_config = Some(config);
        if config.policy == ParallelPolicy::Sequential || config.max_threads == Some(1) {
            self.parallel_pool = None;
        } else {
            let pool = AudioDagPool::with_topology(config, topology);
            if pool.worker_count() <= 1 {
                self.parallel_pool = None;
            } else {
                self.parallel_pool = Some(pool);
            }
        }
        let _ = self.rebuild_topo_order();
    }

    /// Disables parallel execution and gracefully shuts down any active worker pool.
    pub fn disable_parallel(&mut self) {
        self.parallel_pool = None;
        self.parallel_config = None;
        let _ = self.rebuild_topo_order();
    }

    /// Returns `true` when an active multi-core [`AudioDagPool`] is attached to this graph.
    pub fn is_parallel_enabled(&self) -> bool {
        self.parallel_pool.is_some()
    }

    /// Returns the active [`ParallelConfig`] if [`Self::enable_parallel`] was called.
    pub fn parallel_config(&self) -> Option<ParallelConfig> {
        self.parallel_config
    }

    /// Returns a read-only reference to the active [`AudioDagPool`], if enabled.
    pub fn parallel_pool(&self) -> Option<&AudioDagPool> {
        self.parallel_pool.as_ref()
    }

    /// Returns the precomputed topological wavefront levels (nodes within each slice are disjoint).
    pub fn topo_levels(&self) -> Vec<&[usize]> {
        self.topo_levels
            .iter()
            .map(|lvl| lvl.nodes.as_slice())
            .collect()
    }

    /// Returns the precomputed per-CCD node buckets for topological wavefront `level`, if present.
    pub fn topo_level_ccd_buckets(&self, level: usize) -> Option<&[Vec<usize>]> {
        self.topo_levels
            .get(level)
            .map(|lvl| lvl.ccd_buckets.as_slice())
    }

    /// Overrides the CCD affinity hint for `node` and recomputes topological CCD buckets.
    pub fn set_node_affinity(
        &mut self,
        node: NodeId,
        affinity: CcdAffinity,
    ) -> Result<(), HostError> {
        let entry = self
            .nodes
            .get_mut(node.0)
            .ok_or_else(|| HostError::ProcessFailed(format!("invalid node id {}", node.0)))?;
        entry.ccd_affinity = affinity;
        self.rebuild_topo_order()
    }

    /// Overrides the estimated per-instance working-set size (in bytes) for `node` and
    /// recomputes topological CCD buckets.
    pub fn set_node_working_set(
        &mut self,
        node: NodeId,
        bytes: usize,
    ) -> Result<(), HostError> {
        let entry = self
            .nodes
            .get_mut(node.0)
            .ok_or_else(|| HostError::ProcessFailed(format!("invalid node id {}", node.0)))?;
        entry.working_set_bytes = bytes;
        self.rebuild_topo_order()
    }

    /// Returns the active CCD affinity hint for `node`, if present.
    pub fn node_affinity(&self, node: NodeId) -> Option<CcdAffinity> {
        self.nodes.get(node.0).map(|n| n.ccd_affinity)
    }

    /// Returns the active working-set estimate (in bytes) for `node`, if present.
    pub fn node_working_set(&self, node: NodeId) -> Option<usize> {
        self.nodes.get(node.0).map(|n| n.working_set_bytes)
    }

    /// Resizes pre-allocated per-node bus buffers for `sample_rate` and `max_block_size`.
    pub fn prepare(&mut self, sample_rate: f64, max_block_size: usize) {
        self.sample_rate = sample_rate.max(1.0);
        self.max_block_size = max_block_size.max(1);
        for node in &mut self.nodes {
            for bus in &mut node.in_bus_bufs {
                for ch in bus.iter_mut() {
                    if ch.len() < self.max_block_size {
                        ch.resize(self.max_block_size, 0.0);
                    }
                }
            }
            for bus in &mut node.out_bus_bufs {
                for ch in bus.iter_mut() {
                    if ch.len() < self.max_block_size {
                        ch.resize(self.max_block_size, 0.0);
                    }
                }
            }
            for bus in &mut node.prev_out_bus_bufs {
                for ch in bus.iter_mut() {
                    if ch.len() < self.max_block_size {
                        ch.resize(self.max_block_size, 0.0);
                    }
                }
            }
        }
        if let Some(pool) = &self.parallel_pool {
            pool.ensure_caller_pinned();
        }
    }

    /// Activates `plugin` for this graph's sample rate and block size and adds it as a node.
    pub fn add_plugin(&mut self, mut plugin: LoadedPlugin) -> Result<NodeId, HostError> {
        plugin.activate(self.sample_rate, self.max_block_size)?;
        Ok(self.add_node(Box::new(plugin)))
    }

    /// Adds a multi-bus audio processor to the graph, pre-allocating all bus buffers.
    pub fn add_node(&mut self, processor: Box<dyn MultiBusProcessor>) -> NodeId {
        let frames = self.max_block_size;
        let in_bus_bufs = processor
            .input_buses()
            .iter()
            .map(|bus| {
                (0..bus.channel_count as usize)
                    .map(|_| vec![0.0f32; frames])
                    .collect()
            })
            .collect();
        let out_bus_bufs: Vec<Vec<Vec<f32>>> = processor
            .output_buses()
            .iter()
            .map(|bus| {
                (0..bus.channel_count as usize)
                    .map(|_| vec![0.0f32; frames])
                    .collect()
            })
            .collect();
        let prev_out_bus_bufs: Vec<Vec<Vec<f32>>> = processor
            .output_buses()
            .iter()
            .map(|bus| {
                (0..bus.channel_count as usize)
                    .map(|_| vec![0.0f32; frames])
                    .collect()
            })
            .collect();
        let ccd_affinity = processor.ccd_affinity();
        let working_set_bytes = processor.working_set_bytes();
        let id = self.nodes.len();
        self.nodes.push(GraphNode {
            processor,
            in_bus_bufs,
            out_bus_bufs,
            prev_out_bus_bufs,
            in_edges: Vec::new(),
            pipelined_in_edges: Vec::new(),
            has_pipelined_out: false,
            out_dirty_len: 0,
            prev_dirty_len: 0,
            ext_in_buses: Vec::new(),
            pending_events: Vec::with_capacity(64),
            out_events: vec![PluginOutEvent::default(); MAX_OUT_EVENTS_PER_NODE],
            last_error: None,
            ccd_affinity,
            working_set_bytes,
        });
        self.rebuild_topo_order()
            .expect("adding an isolated node cannot create a cycle");
        NodeId(id)
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Connects `(from, from_bus)` output audio to `(to, to_bus)` input audio.
    ///
    /// Returns an error if either node or bus index is out of range or if the edge
    /// would introduce a feedback cycle.
    pub fn connect(
        &mut self,
        from: NodeId,
        from_bus: usize,
        to: NodeId,
        to_bus: usize,
    ) -> Result<(), HostError> {
        self.validate_output_bus(from, from_bus)?;
        self.validate_input_bus(to, to_bus)?;
        if from == to {
            return Err(HostError::ProcessFailed(
                "cannot connect a graph node to itself".into(),
            ));
        }

        let edge = BusEdge {
            from_node: from.0,
            from_bus,
            to_node: to.0,
            to_bus,
        };
        if self.edges.contains(&edge) {
            return Ok(());
        }
        self.edges.push(edge);
        if let Err(err) = self.rebuild_topo_order() {
            self.edges.pop();
            return Err(err);
        }
        Ok(())
    }

    /// Routes `(from, from_bus)` output into `(to, sidechain_bus)` auxiliary/sidechain input.
    pub fn connect_sidechain(
        &mut self,
        from: NodeId,
        from_bus: usize,
        to: NodeId,
        sidechain_bus: usize,
    ) -> Result<(), HostError> {
        self.connect(from, from_bus, to, sidechain_bus)
    }

    /// Connects `(from, from_bus)` output audio to `(to, to_bus)` input audio with a
    /// deterministic 1-block unit delay (pipelined send/return edge).
    ///
    /// Pipelined send edges do **not** add same-block topological dependencies: `to` reads
    /// `from`'s previous-block output while running concurrently in the same wavefront (for
    /// example, executing a V-Cache reverb on CCD0 concurrently with a compute synth on CCD1,
    /// or forming legal 1-block-delayed feedback send/return loops without cycle errors).
    pub fn connect_pipelined_send(
        &mut self,
        from: NodeId,
        from_bus: usize,
        to: NodeId,
        to_bus: usize,
    ) -> Result<(), HostError> {
        self.validate_output_bus(from, from_bus)?;
        self.validate_input_bus(to, to_bus)?;

        let edge = BusEdge {
            from_node: from.0,
            from_bus,
            to_node: to.0,
            to_bus,
        };
        if self.pipelined_edges.contains(&edge) {
            return Ok(());
        }
        self.pipelined_edges.push(edge);
        self.rebuild_topo_order()?;
        Ok(())
    }

    /// Routes external graph input audio into `(node, bus)`.
    pub fn set_graph_input(&mut self, node: NodeId, bus: usize) -> Result<(), HostError> {
        self.validate_input_bus(node, bus)?;
        let target = (node.0, bus);
        if !self.graph_inputs.contains(&target) {
            self.graph_inputs.push(target);
            self.nodes[node.0].ext_in_buses.push(bus);
        }
        Ok(())
    }

    /// Designates `(node, bus)` as the graph's rendered output bus.
    pub fn set_graph_output(&mut self, node: NodeId, bus: usize) -> Result<(), HostError> {
        self.validate_output_bus(node, bus)?;
        self.graph_output = Some((node.0, bus));
        Ok(())
    }

    pub fn set_transport(&mut self, transport: TransportInfo) {
        self.transport = transport;
    }

    pub fn transport(&self) -> &TransportInfo {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut TransportInfo {
        &mut self.transport
    }

    /// Queues one event to be delivered to `node` on the next `process_block` call.
    pub fn send_event(&mut self, node: NodeId, event: HostEvent) -> Result<(), HostError> {
        let entry = self
            .nodes
            .get_mut(node.0)
            .ok_or_else(|| HostError::ProcessFailed(format!("invalid node id {}", node.0)))?;
        entry.pending_events.push(event);
        Ok(())
    }

    /// Processes `frames` samples through all nodes in topological order with shared transport.
    pub fn process_block(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
    ) -> Result<(), HostError> {
        let mut pos = 0usize;
        while pos < frames {
            let chunk = (frames - pos).min(self.max_block_size);
            self.process_chunk(inputs, outputs, pos, chunk)?;
            self.transport.advance(chunk, self.sample_rate);
            pos += chunk;
        }
        Ok(())
    }

    fn process_chunk(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        offset: usize,
        n: usize,
    ) -> Result<(), HostError> {
        let transport = self.transport;

        if self.parallel_pool.is_none() {
            for step in 0..self.topo_order.len() {
                let node_idx = self.topo_order[step];
                process_single_node_sequential(
                    &mut self.nodes,
                    node_idx,
                    inputs,
                    offset,
                    n,
                    &transport,
                )?;
            }
        } else {
            let Self {
                nodes,
                topo_levels,
                parallel_pool,
                ..
            } = self;
            let pool = parallel_pool
                .as_mut()
                .expect("parallel_pool verified Some");

            for level in topo_levels.iter() {
                if level.nodes.len() <= 1 {
                    if let Some(&node_idx) = level.nodes.first() {
                        process_single_node_sequential(
                            nodes, node_idx, inputs, offset, n, &transport,
                        )?;
                    }
                    continue;
                }

                // Derive fresh root pointer strictly for the duration of this level's barrier.
                let nodes_len = nodes.len();
                let nodes_base = DisjointNodesPtr {
                    ptr: nodes.as_mut_ptr(),
                    len: nodes_len,
                };
                let had_error = AtomicBool::new(false);

                pool.dispatch_ccd_buckets(&level.ccd_buckets, |node_idx| {
                    // SAFETY:
                    // 1. `level.ccd_buckets` is a disjoint partition of `level.nodes`, so each
                    //    `node_idx` executed across workers is unique and `< nodes_len`.
                    // 2. Every incoming edge `from_node` belongs strictly to an earlier
                    //    topological level, so `out_bus_bufs` reads are strictly disjoint from
                    //    all mutable `node_idx` writes in this level.
                    // 3. `dispatch_ccd_buckets` guarantees all workers complete and synchronize
                    //    before returning, after which `nodes_base` is no longer accessed.
                    let res = unsafe {
                        process_single_node_disjoint(
                            nodes_base.as_ptr(),
                            nodes_base.len(),
                            node_idx,
                            inputs,
                            offset,
                            n,
                            &transport,
                        )
                    };
                    if let Err(err) = res {
                        // SAFETY: `last_error` on `node_idx` is exclusively written by this
                        // worker for this level; no `&mut GraphNode` overlaps `prev_out_bus_bufs`.
                        unsafe {
                            *std::ptr::addr_of_mut!((*nodes_base.as_ptr().add(node_idx)).last_error) =
                                Some(err);
                        }
                        had_error.store(true, Ordering::Release);
                    }
                });

                if had_error.load(Ordering::Acquire) {
                    let mut first_err: Option<HostError> = None;
                    for &node_idx in &level.nodes {
                        if let Some(err) = nodes[node_idx].last_error.take()
                            && first_err.is_none()
                        {
                            first_err = Some(err);
                        }
                    }
                    if let Some(err) = first_err {
                        return Err(err);
                    }
                }
            }
        }

        // Copy designated graph output bus into caller output slices before rotating
        // pipelined send buffers so graph output always reads the current block's `out_bus_bufs`.
        if let Some((out_node, out_bus)) = self.graph_output
            && let Some(src_bus) = self
                .nodes
                .get(out_node)
                .and_then(|node| node.out_bus_bufs.get(out_bus))
        {
            for (ch, dst) in outputs.iter_mut().enumerate() {
                let dst_end = (offset + n).min(dst.len());
                if offset >= dst_end {
                    continue;
                }
                let copy_n = dst_end - offset;
                if let Some(src) = src_bus.get(ch).or_else(|| src_bus.first()) {
                    dst[offset..offset + copy_n].copy_from_slice(&src[..copy_n]);
                } else {
                    dst[offset..offset + copy_n].fill(0.0);
                }
            }
        } else {
            for dst in outputs.iter_mut() {
                let dst_end = (offset + n).min(dst.len());
                if offset < dst_end {
                    dst[offset..dst_end].fill(0.0);
                }
            }
        }

        // Rotate `out_bus_bufs` -> `prev_out_bus_bufs` strictly single-threaded after all
        // topological wavefronts finish, only for nodes feeding at least one pipelined send.
        for node in &mut self.nodes {
            if !node.has_pipelined_out {
                continue;
            }
            node.out_dirty_len = node.out_dirty_len.max(n);
            std::mem::swap(&mut node.out_bus_bufs, &mut node.prev_out_bus_bufs);
            std::mem::swap(&mut node.out_dirty_len, &mut node.prev_dirty_len);
            if node.prev_dirty_len > n {
                let clear_end = node.prev_dirty_len;
                for bus in &mut node.prev_out_bus_bufs {
                    for ch in bus.iter_mut() {
                        let end = clear_end.min(ch.len());
                        if n < end {
                            ch[n..end].fill(0.0);
                        }
                    }
                }
                node.prev_dirty_len = n;
            }
        }

        Ok(())
    }

    fn validate_input_bus(&self, node: NodeId, bus: usize) -> Result<(), HostError> {
        let entry = self
            .nodes
            .get(node.0)
            .ok_or_else(|| HostError::ProcessFailed(format!("invalid node id {}", node.0)))?;
        if bus >= entry.in_bus_bufs.len() {
            return Err(HostError::ProcessFailed(format!(
                "node {} has {} input buses; bus {bus} out of range",
                node.0,
                entry.in_bus_bufs.len()
            )));
        }
        Ok(())
    }

    fn validate_output_bus(&self, node: NodeId, bus: usize) -> Result<(), HostError> {
        let entry = self
            .nodes
            .get(node.0)
            .ok_or_else(|| HostError::ProcessFailed(format!("invalid node id {}", node.0)))?;
        if bus >= entry.out_bus_bufs.len() {
            return Err(HostError::ProcessFailed(format!(
                "node {} has {} output buses; bus {bus} out of range",
                node.0,
                entry.out_bus_bufs.len()
            )));
        }
        Ok(())
    }

    fn rebuild_topo_order(&mut self) -> Result<(), HostError> {
        let count = self.nodes.len();
        let mut indegree = vec![0usize; count];
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); count];
        let mut parents: Vec<Vec<usize>> = vec![Vec::new(); count];
        let mut unique_children: Vec<Vec<usize>> = vec![Vec::new(); count];

        for edge in &self.edges {
            adj[edge.from_node].push(edge.to_node);
            indegree[edge.to_node] += 1;
            if !parents[edge.to_node].contains(&edge.from_node) {
                parents[edge.to_node].push(edge.from_node);
            }
            if !unique_children[edge.from_node].contains(&edge.to_node) {
                unique_children[edge.from_node].push(edge.to_node);
            }
        }

        let mut current_level: Vec<usize> = (0..count).filter(|&i| indegree[i] == 0).collect();
        let mut order = Vec::with_capacity(count);
        let mut raw_levels: Vec<Vec<usize>> = Vec::new();

        while !current_level.is_empty() {
            let mut next_level = Vec::new();
            for &u in &current_level {
                order.push(u);
                for &v in &adj[u] {
                    indegree[v] -= 1;
                    if indegree[v] == 0 {
                        next_level.push(v);
                    }
                }
            }
            raw_levels.push(current_level);
            next_level.sort_unstable();
            current_level = next_level;
        }

        if order.len() != count {
            return Err(HostError::ProcessFailed(
                "routing connection creates a cycle in HostGraph".into(),
            ));
        }

        // Acyclicity verified: rebuild per-node incoming edges in exact edge insertion order
        // so floating-point mixing order is 0-ULP identical between sequential and parallel runs.
        for node in &mut self.nodes {
            node.in_edges.clear();
            node.pipelined_in_edges.clear();
            node.has_pipelined_out = false;
        }
        for &edge in &self.edges {
            self.nodes[edge.to_node].in_edges.push(IncomingEdge {
                from_node: edge.from_node,
                from_bus: edge.from_bus,
                to_bus: edge.to_bus,
            });
        }
        for &edge in &self.pipelined_edges {
            self.nodes[edge.to_node]
                .pipelined_in_edges
                .push(IncomingEdge {
                    from_node: edge.from_node,
                    from_bus: edge.from_bus,
                    to_bus: edge.to_bus,
                });
            self.nodes[edge.from_node].has_pipelined_out = true;
        }

        // Partition each topological level across active CCD domains with optional heterogeneous
        // asymmetric-L3 placement (Pass 0), chain locality (Pass 1), and proportional quota fill
        // (Pass 2, favoring CCD0 for remainders).
        let ccd_weights: Vec<usize> = self
            .parallel_pool
            .as_ref()
            .map(|p| p.ccd_worker_counts().to_vec())
            .unwrap_or_else(|| vec![1]);
        let hetero_topo: Option<&CpuTopology> = self
            .parallel_pool
            .as_ref()
            .filter(|p| p.is_heterogeneous_active())
            .map(AudioDagPool::topology);
        let num_ccds = ccd_weights.len().max(1);
        let total_weight: usize = ccd_weights.iter().sum::<usize>().max(1);
        let mut node_ccd = vec![0usize; count];
        let mut levels = Vec::with_capacity(raw_levels.len());

        for level_nodes in raw_levels {
            let mut ccd_buckets: Vec<Vec<usize>> = vec![Vec::new(); num_ccds];
            if num_ccds <= 1 || level_nodes.len() <= 1 {
                for &u in &level_nodes {
                    node_ccd[u] = 0;
                    ccd_buckets[0].push(u);
                }
            } else {
                // Compute ideal per-CCD node targets proportional to physical core count,
                // giving odd remainders to CCD0 (largest L3 / 3D V-Cache) first.
                let n = level_nodes.len();
                let mut targets = vec![0usize; num_ccds];
                let mut assigned_target = 0usize;
                for c in 0..num_ccds {
                    targets[c] = (n * ccd_weights[c]) / total_weight;
                    assigned_target += targets[c];
                }
                let mut rem = n.saturating_sub(assigned_target);
                let mut c_rem = 0usize;
                while rem > 0 {
                    targets[c_rem % num_ccds] += 1;
                    rem -= 1;
                    c_rem += 1;
                }

                let mut assigned: Vec<Option<usize>> = vec![None; n];
                let mut counts = vec![0usize; num_ccds];

                // Pass 0 (HeterogeneousCcd on asymmetric-L3 CPUs):
                // Classify V-Cache nodes (explicit VCacheCcd0, >= 1 MiB/instance, or aggregate
                // working set exceeding 75% of CCD1's L3) strictly into CCD0, and compute-bound
                // nodes (explicit ComputeCcd1 or small Auto peers coexisting with V-Cache nodes)
                // strictly into CCD1.
                if let Some(topo) = hetero_topo {
                    let mut vcache_agg_bytes = 0usize;
                    let mut auto_small_agg_bytes = 0usize;
                    let mut has_explicit_or_large_vcache = false;

                    for &u in &level_nodes {
                        let node = &self.nodes[u];
                        let is_vcache = node.ccd_affinity == CcdAffinity::VCacheCcd0
                            || (node.ccd_affinity == CcdAffinity::Auto
                                && node.working_set_bytes >= DEFAULT_VCACHE_INSTANCE_THRESHOLD);
                        if is_vcache {
                            has_explicit_or_large_vcache = true;
                            vcache_agg_bytes = vcache_agg_bytes.saturating_add(node.working_set_bytes);
                        } else if node.ccd_affinity == CcdAffinity::Auto && node.working_set_bytes > 0
                        {
                            auto_small_agg_bytes =
                                auto_small_agg_bytes.saturating_add(node.working_set_bytes);
                        }
                    }

                    let ccd1_l3 = topo.ccds.get(1).map(|c| c.l3_size_bytes).unwrap_or(0);
                    let agg_threshold = if ccd1_l3 > 0 {
                        (ccd1_l3.saturating_mul(3) / 4).max(1)
                    } else {
                        DEFAULT_VCACHE_AGGREGATE_THRESHOLD
                    };
                    let has_vcache_peers =
                        has_explicit_or_large_vcache || auto_small_agg_bytes >= agg_threshold;

                    for (pos, &u) in level_nodes.iter().enumerate() {
                        let node = &self.nodes[u];
                        let inst = node.working_set_bytes;
                        let hint = node.ccd_affinity;
                        let agg = if hint == CcdAffinity::VCacheCcd0
                            || inst >= DEFAULT_VCACHE_INSTANCE_THRESHOLD
                        {
                            vcache_agg_bytes
                        } else if inst > 0 {
                            auto_small_agg_bytes
                        } else {
                            0
                        };
                        let ws = WorkingSetProfile {
                            instance_bytes: inst,
                            aggregate_bytes: agg,
                        };
                        if let Some(ccd) = topo.classify_ccd(ws, hint, has_vcache_peers)
                            && ccd < num_ccds
                        {
                            assigned[pos] = Some(ccd);
                            counts[ccd] += 1;
                        }
                    }
                }

                // Pass 1: Check for chain-local CCD inheritance from single-child upstream parents.
                for (pos, &u) in level_nodes.iter().enumerate() {
                    if assigned[pos].is_some() {
                        continue;
                    }
                    let mut votes = vec![0usize; num_ccds];
                    let mut total_votes = 0usize;
                    for &p in &parents[u] {
                        if unique_children[p].len() == 1 {
                            votes[node_ccd[p]] += 1;
                            total_votes += 1;
                        }
                    }
                    if total_votes > 0 {
                        let best_ccd = votes
                            .iter()
                            .enumerate()
                            .max_by(|(ci_a, va), (ci_b, vb)| va.cmp(vb).then_with(|| ci_b.cmp(ci_a)))
                            .map(|(ci, _)| ci)
                            .unwrap_or(0);
                        assigned[pos] = Some(best_ccd);
                        counts[best_ccd] += 1;
                    }
                }

                // Pass 2: Assign remaining nodes in contiguous blocks filling each CCD's quota.
                let mut quotas: Vec<usize> = (0..num_ccds)
                    .map(|c| targets[c].saturating_sub(counts[c]))
                    .collect();
                let mut next_ccd = 0usize;
                for slot in assigned.iter_mut() {
                    if slot.is_some() {
                        continue;
                    }
                    while next_ccd < num_ccds && quotas[next_ccd] == 0 {
                        next_ccd += 1;
                    }
                    let chosen = if next_ccd < num_ccds {
                        quotas[next_ccd] -= 1;
                        next_ccd
                    } else {
                        counts
                            .iter()
                            .enumerate()
                            .min_by(|(ci_a, ca), (ci_b, cb)| ca.cmp(cb).then_with(|| ci_a.cmp(ci_b)))
                            .map(|(ci, _)| ci)
                            .unwrap_or(0)
                    };
                    *slot = Some(chosen);
                    counts[chosen] += 1;
                }

                for (pos, &u) in level_nodes.iter().enumerate() {
                    let c = assigned[pos].unwrap_or(0);
                    node_ccd[u] = c;
                    ccd_buckets[c].push(u);
                }
            }

            levels.push(LevelPlan {
                nodes: level_nodes,
                ccd_buckets,
            });
        }

        self.topo_order = order;
        self.topo_levels = levels;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct DisjointNodesPtr {
    ptr: *mut GraphNode,
    len: usize,
}

impl DisjointNodesPtr {
    #[inline]
    fn as_ptr(&self) -> *mut GraphNode {
        self.ptr
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }
}

// SAFETY: Used strictly within one topological wavefront level barrier where each worker
// exclusively mutates its assigned distinct `node_idx` and only reads `out_bus_bufs` from
// strictly earlier topological levels (disjoint from all mutable nodes in the current level).
unsafe impl Send for DisjointNodesPtr {}
unsafe impl Sync for DisjointNodesPtr {}

fn process_single_node_sequential(
    nodes: &mut [GraphNode],
    node_idx: usize,
    inputs: &[&[f32]],
    offset: usize,
    n: usize,
    transport: &TransportInfo,
) -> Result<(), HostError> {
    // 1. Clear all input bus buffers for this node.
    for bus in &mut nodes[node_idx].in_bus_bufs {
        for ch in bus.iter_mut() {
            ch[..n].fill(0.0);
        }
    }

    // 2. Mix external graph input if routed into this node.
    {
        let node = &mut nodes[node_idx];
        for &target_bus in &node.ext_in_buses {
            if let Some(dst_bus) = node.in_bus_bufs.get_mut(target_bus) {
                mix_external_slices(inputs, dst_bus, offset, n);
            }
        }
    }

    // 3. Mix connected upstream output buses into this node's input buses.
    let in_edge_count = nodes[node_idx].in_edges.len();
    for ei in 0..in_edge_count {
        let edge = nodes[node_idx].in_edges[ei];
        debug_assert_ne!(edge.from_node, node_idx);
        let (src_node, dst_node) = if edge.from_node < node_idx {
            let (left, right) = nodes.split_at_mut(node_idx);
            (&left[edge.from_node], &mut right[0])
        } else {
            let (left, right) = nodes.split_at_mut(edge.from_node);
            (&right[0], &mut left[node_idx])
        };
        if let (Some(src_bus), Some(dst_bus)) = (
            src_node.out_bus_bufs.get(edge.from_bus),
            dst_node.in_bus_bufs.get_mut(edge.to_bus),
        ) {
            mix_bus_buffers(src_bus, dst_bus, n);
        }
    }

    // 3b. Mix 1-block-delayed pipelined sends from previous-block output buses in exact
    // insertion order so sequential and parallel runs remain 0-ULP identical.
    let pipelined_count = nodes[node_idx].pipelined_in_edges.len();
    for ei in 0..pipelined_count {
        let edge = nodes[node_idx].pipelined_in_edges[ei];
        if edge.from_node == node_idx {
            let node = &mut nodes[node_idx];
            if let (Some(src_bus), Some(dst_bus)) = (
                node.prev_out_bus_bufs.get(edge.from_bus),
                node.in_bus_bufs.get_mut(edge.to_bus),
            ) {
                mix_bus_buffers(src_bus, dst_bus, n);
            }
        } else {
            let (src_node, dst_node) = if edge.from_node < node_idx {
                let (left, right) = nodes.split_at_mut(node_idx);
                (&left[edge.from_node], &mut right[0])
            } else {
                let (left, right) = nodes.split_at_mut(edge.from_node);
                (&right[0], &mut left[node_idx])
            };
            if let (Some(src_bus), Some(dst_bus)) = (
                src_node.prev_out_bus_bufs.get(edge.from_bus),
                dst_node.in_bus_bufs.get_mut(edge.to_bus),
            ) {
                mix_bus_buffers(src_bus, dst_bus, n);
            }
        }
    }

    // 4. Clear output bus buffers and invoke node's multi-bus processor.
    let node = &mut nodes[node_idx];
    for bus in &mut node.out_bus_bufs {
        for ch in bus.iter_mut() {
            ch[..n].fill(0.0);
        }
    }

    invoke_node_process(
        node.processor.as_mut(),
        &node.in_bus_bufs,
        &mut node.out_bus_bufs,
        &node.pending_events,
        &mut node.out_events,
        n,
        transport,
    )?;
    node.pending_events.clear();
    Ok(())
}

/// Processes one node inside a parallel wavefront level using disjoint element/field pointers.
///
/// # Safety
/// - `nodes_ptr` must be valid for `nodes_len` contiguous `GraphNode` elements for the duration
///   of this call, and `node_idx < nodes_len`.
/// - No other thread may mutate `in_bus_bufs`, `out_bus_bufs`, `processor`, `pending_events`,
///   `out_events`, or `last_error` on `nodes_ptr.add(node_idx)` concurrently.
/// - Every `edge.from_node` in `in_edges` must be `< nodes_len`, distinct from `node_idx`, and
///   no thread may mutate `(*nodes_ptr.add(edge.from_node)).out_bus_bufs` concurrently.
/// - `prev_out_bus_bufs` across all nodes `0..nodes_len` is strictly read-only for the entire
///   duration of all parallel wavefront levels (never covered by any `&mut`).
unsafe fn process_single_node_disjoint(
    nodes_ptr: *mut GraphNode,
    nodes_len: usize,
    node_idx: usize,
    inputs: &[&[f32]],
    offset: usize,
    n: usize,
    transport: &TransportInfo,
) -> Result<(), HostError> {
    debug_assert!(node_idx < nodes_len);
    // Project strictly to fields owned by this worker; never materialize `&mut GraphNode`
    // because other workers in the same wavefront may concurrently read `prev_out_bus_bufs`.
    let node_ptr = unsafe { nodes_ptr.add(node_idx) };
    let in_bus_bufs = unsafe { &mut *std::ptr::addr_of_mut!((*node_ptr).in_bus_bufs) };
    let out_bus_bufs = unsafe { &mut *std::ptr::addr_of_mut!((*node_ptr).out_bus_bufs) };
    let ext_in_buses = unsafe { &*std::ptr::addr_of!((*node_ptr).ext_in_buses) };
    let in_edges = unsafe { &*std::ptr::addr_of!((*node_ptr).in_edges) };
    let pipelined_in_edges = unsafe { &*std::ptr::addr_of!((*node_ptr).pipelined_in_edges) };
    let pending_events = unsafe { &mut *std::ptr::addr_of_mut!((*node_ptr).pending_events) };
    let out_events = unsafe { &mut *std::ptr::addr_of_mut!((*node_ptr).out_events) };
    let processor = unsafe { &mut **std::ptr::addr_of_mut!((*node_ptr).processor) };

    // 1. Clear all input bus buffers for this node.
    for bus in in_bus_bufs.iter_mut() {
        for ch in bus.iter_mut() {
            ch[..n].fill(0.0);
        }
    }

    // 2. Mix external graph input if routed into this node.
    for &target_bus in ext_in_buses {
        if let Some(dst_bus) = in_bus_bufs.get_mut(target_bus) {
            mix_external_slices(inputs, dst_bus, offset, n);
        }
    }

    // 3. Mix connected upstream output buses into this node's input buses.
    for &edge in in_edges {
        debug_assert!(edge.from_node < nodes_len && edge.from_node != node_idx);
        let src_out_bufs: &[Vec<Vec<f32>>] =
            unsafe { &*std::ptr::addr_of!((*nodes_ptr.add(edge.from_node)).out_bus_bufs) };
        if let (Some(src_bus), Some(dst_bus)) = (
            src_out_bufs.get(edge.from_bus),
            in_bus_bufs.get_mut(edge.to_bus),
        ) {
            mix_bus_buffers(src_bus, dst_bus, n);
        }
    }

    // 3b. Mix 1-block-delayed pipelined sends from strictly read-only `prev_out_bus_bufs`.
    for &edge in pipelined_in_edges {
        debug_assert!(edge.from_node < nodes_len);
        let src_prev_bufs: &[Vec<Vec<f32>>] =
            unsafe { &*std::ptr::addr_of!((*nodes_ptr.add(edge.from_node)).prev_out_bus_bufs) };
        if let (Some(src_bus), Some(dst_bus)) = (
            src_prev_bufs.get(edge.from_bus),
            in_bus_bufs.get_mut(edge.to_bus),
        ) {
            mix_bus_buffers(src_bus, dst_bus, n);
        }
    }

    // 4. Clear output bus buffers and invoke node's multi-bus processor.
    for bus in out_bus_bufs.iter_mut() {
        for ch in bus.iter_mut() {
            ch[..n].fill(0.0);
        }
    }

    invoke_node_process(
        processor,
        in_bus_bufs,
        out_bus_bufs,
        pending_events,
        out_events,
        n,
        transport,
    )?;
    pending_events.clear();
    Ok(())
}

fn mix_external_slices(inputs: &[&[f32]], dst_bus: &mut [Vec<f32>], offset: usize, n: usize) {
    if inputs.is_empty() || dst_bus.is_empty() {
        return;
    }
    for (ch, dst) in dst_bus.iter_mut().enumerate() {
        let src = inputs
            .get(ch)
            .or_else(|| inputs.first())
            .copied()
            .unwrap_or(&[]);
        if offset >= src.len() {
            continue;
        }
        let copy_n = n.min(src.len() - offset);
        for i in 0..copy_n {
            dst[i] += src[offset + i];
        }
    }
}

fn mix_bus_buffers(src_bus: &[Vec<f32>], dst_bus: &mut [Vec<f32>], n: usize) {
    if src_bus.is_empty() || dst_bus.is_empty() {
        return;
    }
    for (ch, dst) in dst_bus.iter_mut().enumerate() {
        let src = src_bus.get(ch).or_else(|| src_bus.first());
        if let Some(src) = src {
            let copy_n = n.min(src.len()).min(dst.len());
            for i in 0..copy_n {
                dst[i] += src[i];
            }
        }
    }
}

const MAX_STACK_BUSES: usize = 16;
const MAX_STACK_CHANNELS: usize = 64;

fn invoke_node_process(
    processor: &mut dyn MultiBusProcessor,
    in_bus_bufs: &[Vec<Vec<f32>>],
    out_bus_bufs: &mut [Vec<Vec<f32>>],
    pending_events: &[HostEvent],
    out_events: &mut [PluginOutEvent],
    n: usize,
    transport: &TransportInfo,
) -> Result<usize, HostError> {
    let n_in_buses = in_bus_bufs.len();
    let n_out_buses = out_bus_bufs.len();
    let total_in_ch: usize = in_bus_bufs.iter().map(Vec::len).sum();
    let total_out_ch: usize = out_bus_bufs.iter().map(Vec::len).sum();

    if n_in_buses <= MAX_STACK_BUSES
        && total_in_ch <= MAX_STACK_CHANNELS
        && n_out_buses <= MAX_STACK_BUSES
        && total_out_ch <= MAX_STACK_CHANNELS
    {
        // Fast path: assemble multi-bus slice tables completely on the stack (zero heap allocations).
        let mut in_ch_storage: [&[f32]; MAX_STACK_CHANNELS] = [&[]; MAX_STACK_CHANNELS];
        let mut in_bus_ranges = [(0usize, 0usize); MAX_STACK_BUSES];
        let mut in_cursor = 0usize;
        for (bi, bus) in in_bus_bufs.iter().enumerate() {
            let start = in_cursor;
            for ch in bus {
                in_ch_storage[in_cursor] = &ch[..n];
                in_cursor += 1;
            }
            in_bus_ranges[bi] = (start, in_cursor);
        }
        let mut in_buses: [&[&[f32]]; MAX_STACK_BUSES] = [&[]; MAX_STACK_BUSES];
        for (bi, &(start, end)) in in_bus_ranges[..n_in_buses].iter().enumerate() {
            in_buses[bi] = &in_ch_storage[start..end];
        }

        let mut out_ch_storage: [&mut [f32]; MAX_STACK_CHANNELS] =
            std::array::from_fn(|_| &mut [][..]);
        let mut out_bus_lens = [0usize; MAX_STACK_BUSES];
        let mut out_cursor = 0usize;
        for (bi, bus) in out_bus_bufs.iter_mut().enumerate() {
            out_bus_lens[bi] = bus.len();
            for ch in bus.iter_mut() {
                out_ch_storage[out_cursor] = &mut ch[..n];
                out_cursor += 1;
            }
        }
        let mut out_buses: [&mut [&mut [f32]]; MAX_STACK_BUSES] =
            std::array::from_fn(|_| &mut [][..]);
        let mut rest = &mut out_ch_storage[..out_cursor];
        for (bi, &len) in out_bus_lens[..n_out_buses].iter().enumerate() {
            let (head, tail) = rest.split_at_mut(len);
            out_buses[bi] = head;
            rest = tail;
        }

        return processor.process_buses(
            &in_buses[..n_in_buses],
            &mut out_buses[..n_out_buses],
            n,
            pending_events,
            out_events,
            Some(transport),
        );
    }

    let in_bus_slices: Vec<Vec<&[f32]>> = in_bus_bufs
        .iter()
        .map(|bus| bus.iter().map(|ch| &ch[..n]).collect())
        .collect();
    let in_buses: Vec<&[&[f32]]> = in_bus_slices.iter().map(Vec::as_slice).collect();

    let mut out_bus_slices: Vec<Vec<&mut [f32]>> = out_bus_bufs
        .iter_mut()
        .map(|bus| bus.iter_mut().map(|ch| &mut ch[..n]).collect())
        .collect();
    let mut out_buses: Vec<&mut [&mut [f32]]> =
        out_bus_slices.iter_mut().map(Vec::as_mut_slice).collect();

    processor.process_buses(
        &in_buses,
        &mut out_buses,
        n,
        pending_events,
        out_events,
        Some(transport),
    )
}

#[cfg(test)]
mod tests {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    use super::*;
    use crate::scheduler::CcdInfo;

    thread_local! {
        static GRAPH_ALLOC_COUNTING: Cell<bool> = const { Cell::new(false) };
        static GRAPH_ALLOC_COUNT: Cell<u64> = const { Cell::new(0) };
    }

    struct LibTestCountingAlloc;

    unsafe impl GlobalAlloc for LibTestCountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = GRAPH_ALLOC_COUNTING.try_with(|c| {
                if c.get() {
                    let _ = GRAPH_ALLOC_COUNT.try_with(|n| n.set(n.get().saturating_add(1)));
                }
            });
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let _ = GRAPH_ALLOC_COUNTING.try_with(|c| {
                if c.get() {
                    let _ = GRAPH_ALLOC_COUNT.try_with(|n| n.set(n.get().saturating_add(1)));
                }
            });
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let _ = GRAPH_ALLOC_COUNTING.try_with(|c| {
                if c.get() {
                    let _ = GRAPH_ALLOC_COUNT.try_with(|n| n.set(n.get().saturating_add(1)));
                }
            });
            unsafe { System.realloc(ptr, layout, new_size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static LIB_TEST_GLOBAL_ALLOC: LibTestCountingAlloc = LibTestCountingAlloc;

    fn measure_thread_allocs<F: FnOnce()>(f: F) -> u64 {
        GRAPH_ALLOC_COUNT.with(|n| n.set(0));
        GRAPH_ALLOC_COUNTING.with(|c| c.set(true));
        f();
        GRAPH_ALLOC_COUNTING.with(|c| c.set(false));
        GRAPH_ALLOC_COUNT.with(Cell::get)
    }

    struct AffineScaleNode {
        in_buses: Vec<AudioPortInfo>,
        out_buses: Vec<AudioPortInfo>,
        gain: f32,
        bias: f32,
        working_set: usize,
        affinity: CcdAffinity,
    }

    impl AffineScaleNode {
        fn stereo(gain: f32, bias: f32, working_set: usize, affinity: CcdAffinity) -> Self {
            Self {
                in_buses: vec![AudioPortInfo {
                    index: 0,
                    name: "In".into(),
                    channel_count: 2,
                    is_main: true,
                }],
                out_buses: vec![AudioPortInfo {
                    index: 0,
                    name: "Out".into(),
                    channel_count: 2,
                    is_main: true,
                }],
                gain,
                bias,
                working_set,
                affinity,
            }
        }
    }

    impl MultiBusProcessor for AffineScaleNode {
        fn input_buses(&self) -> &[AudioPortInfo] {
            &self.in_buses
        }

        fn output_buses(&self) -> &[AudioPortInfo] {
            &self.out_buses
        }

        fn working_set_bytes(&self) -> usize {
            self.working_set
        }

        fn ccd_affinity(&self) -> CcdAffinity {
            self.affinity
        }

        fn process_buses(
            &mut self,
            inputs: &[&[&[f32]]],
            outputs: &mut [&mut [&mut [f32]]],
            frames: usize,
            _in_events: &[HostEvent],
            _out_events: &mut [PluginOutEvent],
            _transport: Option<&TransportInfo>,
        ) -> Result<usize, HostError> {
            if let (Some(in_bus), Some(out_bus)) = (inputs.first(), outputs.first_mut()) {
                for (dst, src) in out_bus.iter_mut().zip(in_bus.iter()) {
                    for i in 0..frames {
                        dst[i] = src[i].mul_add(self.gain, self.bias);
                    }
                }
            }
            Ok(0)
        }
    }

    fn asymmetric_two_ccd_topology() -> CpuTopology {
        CpuTopology::from_ccds(
            vec![
                CcdInfo {
                    id: 0,
                    physical_cores: vec![0, 1, 2, 3],
                    l3_size_bytes: 96 * 1024 * 1024,
                },
                CcdInfo {
                    id: 1,
                    physical_cores: vec![4, 5, 6, 7],
                    l3_size_bytes: 32 * 1024 * 1024,
                },
            ],
            8,
        )
    }

    #[test]
    fn pipelined_send_places_compute_and_vcache_peers_in_wavefront_0_across_ccds() {
        let mut graph = HostGraph::new(48_000.0, 64);
        let synth = graph.add_node(Box::new(AffineScaleNode::stereo(
            1.0,
            0.0,
            64 * 1024,
            CcdAffinity::ComputeCcd1,
        )));
        let fdn_reverb = graph.add_node(Box::new(AffineScaleNode::stereo(
            0.5,
            0.0,
            8 * 1024 * 1024,
            CcdAffinity::VCacheCcd0,
        )));
        let master_sum = graph.add_node(Box::new(AffineScaleNode::stereo(
            1.0,
            0.0,
            16 * 1024,
            CcdAffinity::Auto,
        )));

        graph.set_graph_input(synth, 0).unwrap();
        // 1-block pipelined send: synth -> fdn_reverb does NOT serialize them!
        graph.connect_pipelined_send(synth, 0, fdn_reverb, 0).unwrap();
        // Both feed master_sum in Wavefront 1.
        graph.connect(synth, 0, master_sum, 0).unwrap();
        graph.connect(fdn_reverb, 0, master_sum, 0).unwrap();
        graph.set_graph_output(master_sum, 0).unwrap();

        let cfg = ParallelConfig {
            policy: ParallelPolicy::HeterogeneousCcd,
            max_threads: Some(4),
            ..ParallelConfig::default()
        };
        graph.enable_parallel_with_topology(cfg, asymmetric_two_ccd_topology());

        // Wavefront 0 contains BOTH synth and fdn_reverb concurrently.
        let levels = graph.topo_levels();
        assert_eq!(levels.len(), 2);
        assert_eq!(levels[0], &[synth.0, fdn_reverb.0]);
        assert_eq!(levels[1], &[master_sum.0]);

        // Under HeterogeneousCcd, CCD0 (96 MiB 3D V-Cache) gets fdn_reverb and CCD1 gets synth!
        let buckets = graph.topo_level_ccd_buckets(0).expect("wavefront 0 buckets");
        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0], vec![fdn_reverb.0]);
        assert_eq!(buckets[1], vec![synth.0]);
    }

    #[test]
    fn pipelined_send_delivers_exact_one_block_delay_and_clears_shrunk_tails() {
        let mut graph = HostGraph::new(48_000.0, 64);
        let sender = graph.add_node(Box::new(AffineScaleNode::stereo(
            2.0,
            0.0,
            0,
            CcdAffinity::Auto,
        )));
        let receiver = graph.add_node(Box::new(AffineScaleNode::stereo(
            0.5,
            0.0,
            0,
            CcdAffinity::Auto,
        )));

        graph.set_graph_input(sender, 0).unwrap();
        graph.connect_pipelined_send(sender, 0, receiver, 0).unwrap();
        graph.set_graph_output(receiver, 0).unwrap();

        // Block 0: input = 1.0 -> sender emits 2.0, receiver reads initial silence (0.0).
        let b0_in = [1.0f32; 64];
        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];
        {
            let mut outs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
            graph.process_block(&[&b0_in, &b0_in], &mut outs, 64).unwrap();
        }
        assert!(out_l.iter().all(|&s| s == 0.0));
        assert!(out_r.iter().all(|&s| s == 0.0));

        // Block 1 (short 32-sample block): input = 3.0 -> sender emits 6.0 in [0..32],
        // receiver reads Block 0's sender output (2.0 * 0.5 = 1.0) in [0..32].
        let b1_in = [3.0f32; 32];
        {
            let mut outs: [&mut [f32]; 2] = [&mut out_l[..32], &mut out_r[..32]];
            graph.process_block(&[&b1_in, &b1_in], &mut outs, 32).unwrap();
        }
        assert!(out_l[..32].iter().all(|&s| (s - 1.0).abs() < 1e-6));

        // Block 2 (back to 64 samples): input = 0.0 -> receiver reads Block 1's output:
        // [0..32] == 6.0 * 0.5 = 3.0, and [32..64] MUST be clean 0.0 (no stale Block 0 leakage).
        let b2_in = [0.0f32; 64];
        {
            let mut outs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
            graph.process_block(&[&b2_in, &b2_in], &mut outs, 64).unwrap();
        }
        assert!(out_l[..32].iter().all(|&s| (s - 3.0).abs() < 1e-6));
        assert!(
            out_l[32..64].iter().all(|&s| s == 0.0),
            "shrunk block tail must stay zeroed when later block grows"
        );
    }

    #[test]
    fn pipelined_send_supports_legal_feedback_loops_and_0ulp_parallel_parity() {
        fn build_feedback_graph(parallel: bool) -> HostGraph {
            let mut graph = HostGraph::new(48_000.0, 64);
            // Node A (ComputeCcd1): passes external input + 1-block-delayed return from B.
            let node_a = graph.add_node(Box::new(AffineScaleNode::stereo(
                1.0,
                0.0,
                32 * 1024,
                CcdAffinity::ComputeCcd1,
            )));
            // Node B (VCacheCcd0): attenuated wet send fed instantly from A, feeding back to A
            // via 1-block pipelined return.
            let node_b = graph.add_node(Box::new(AffineScaleNode::stereo(
                0.5,
                0.0,
                4 * 1024 * 1024,
                CcdAffinity::VCacheCcd0,
            )));
            // Node C (VCacheCcd0): parallel FDN peer in Wavefront 0 fed via pipelined send from A
            // + self-feedback pipelined loop!
            let node_c = graph.add_node(Box::new(AffineScaleNode::stereo(
                0.25,
                0.0,
                8 * 1024 * 1024,
                CcdAffinity::VCacheCcd0,
            )));
            // Node D (master sum): sums instant outputs of B and C.
            let node_d = graph.add_node(Box::new(AffineScaleNode::stereo(
                1.0,
                0.0,
                16 * 1024,
                CcdAffinity::Auto,
            )));

            graph.set_graph_input(node_a, 0).unwrap();
            // Instant A -> B, pipelined B -> A (legal 1-block feedback loop!).
            graph.connect(node_a, 0, node_b, 0).unwrap();
            graph.connect_pipelined_send(node_b, 0, node_a, 0).unwrap();
            // Instant cycle B -> A must still be rejected.
            assert!(graph.connect(node_b, 0, node_a, 0).is_err());

            // Pipelined A -> C and self-feedback C -> C.
            graph.connect_pipelined_send(node_a, 0, node_c, 0).unwrap();
            graph.connect_pipelined_send(node_c, 0, node_c, 0).unwrap();

            graph.connect(node_b, 0, node_d, 0).unwrap();
            graph.connect(node_c, 0, node_d, 0).unwrap();
            graph.set_graph_output(node_d, 0).unwrap();

            // Wavefront 0 has both node_a (ComputeCcd1) and node_c (VCacheCcd0).
            assert_eq!(graph.topo_levels()[0], &[node_a.0, node_c.0]);

            if parallel {
                let cfg = ParallelConfig {
                    policy: ParallelPolicy::HeterogeneousCcd,
                    max_threads: Some(4),
                    ..ParallelConfig::default()
                };
                graph.enable_parallel_with_topology(cfg, asymmetric_two_ccd_topology());
            }
            graph.prepare(48_000.0, 64);
            graph
        }

        let mut seq = build_feedback_graph(false);
        let mut par = build_feedback_graph(true);
        assert!(par.is_parallel_enabled());

        // Impulse in block 0, followed by 5 decaying blocks of silence.
        for block in 0..6 {
            let mut in_l = [0.0f32; 64];
            let mut in_r = [0.0f32; 64];
            if block == 0 {
                for i in 0..64 {
                    in_l[i] = 1.0 + (i as f32) * 0.01;
                    in_r[i] = -0.5 + (i as f32) * 0.005;
                }
            }
            let mut seq_l = [0.0f32; 64];
            let mut seq_r = [0.0f32; 64];
            let mut par_l = [0.0f32; 64];
            let mut par_r = [0.0f32; 64];

            {
                let mut outs: [&mut [f32]; 2] = [&mut seq_l, &mut seq_r];
                seq.process_block(&[&in_l, &in_r], &mut outs, 64).unwrap();
            }
            {
                let mut outs: [&mut [f32]; 2] = [&mut par_l, &mut par_r];
                par.process_block(&[&in_l, &in_r], &mut outs, 64).unwrap();
            }

            // 0-ULP bit-exact parity across every sample and both channels!
            for i in 0..64 {
                assert_eq!(
                    seq_l[i].to_bits(),
                    par_l[i].to_bits(),
                    "0-ULP mismatch on L block={block} sample={i}: seq={} par={}",
                    seq_l[i],
                    par_l[i]
                );
                assert_eq!(
                    seq_r[i].to_bits(),
                    par_r[i].to_bits(),
                    "0-ULP mismatch on R block={block} sample={i}: seq={} par={}",
                    seq_r[i],
                    par_r[i]
                );
            }

            // Verify analytical geometric decay on sample 0 of L:
            // Block 0: A=1.0, B=0.5, C=0.0 -> D=0.5
            // Block 1: A=0.5, B=0.25, C=0.25 -> D=0.5
            // Block 2: A=0.25, B=0.125, C=(0.5+0.25)*0.25=0.1875 -> D=0.3125
            if block == 0 {
                assert!((seq_l[0] - 0.5).abs() < 1e-6);
            } else if block == 1 {
                assert!((seq_l[0] - 0.5).abs() < 1e-6);
            } else if block == 2 {
                assert!((seq_l[0] - 0.3125).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn pipelined_send_process_block_performs_zero_rt_heap_allocations() {
        let mut graph = HostGraph::new(48_000.0, 64);
        let synth = graph.add_node(Box::new(AffineScaleNode::stereo(
            1.0,
            0.0,
            64 * 1024,
            CcdAffinity::ComputeCcd1,
        )));
        let fdn = graph.add_node(Box::new(AffineScaleNode::stereo(
            0.5,
            0.0,
            8 * 1024 * 1024,
            CcdAffinity::VCacheCcd0,
        )));
        graph.set_graph_input(synth, 0).unwrap();
        graph.connect_pipelined_send(synth, 0, fdn, 0).unwrap();
        graph.connect_pipelined_send(fdn, 0, synth, 0).unwrap();
        graph.set_graph_output(fdn, 0).unwrap();
        graph.prepare(48_000.0, 64);

        let in_l = [0.5f32; 64];
        let in_r = [-0.25f32; 64];
        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];

        // Sequential zero-alloc check.
        let seq_allocs = measure_thread_allocs(|| {
            for _ in 0..8 {
                let mut outs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
                graph.process_block(&[&in_l, &in_r], &mut outs, 64).unwrap();
            }
        });
        assert_eq!(seq_allocs, 0, "sequential pipelined send must not allocate");

        // Heterogeneous parallel zero-alloc check on the audio thread.
        let cfg = ParallelConfig {
            policy: ParallelPolicy::HeterogeneousCcd,
            max_threads: Some(4),
            ..ParallelConfig::default()
        };
        graph.enable_parallel_with_topology(cfg, asymmetric_two_ccd_topology());
        graph.prepare(48_000.0, 64);

        // Warm up workers once.
        {
            let mut outs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
            graph.process_block(&[&in_l, &in_r], &mut outs, 64).unwrap();
        }

        let par_allocs = measure_thread_allocs(|| {
            for _ in 0..8 {
                let mut outs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
                graph.process_block(&[&in_l, &in_r], &mut outs, 64).unwrap();
            }
        });
        assert_eq!(
            par_allocs, 0,
            "parallel heterogeneous pipelined send must not allocate on RT thread"
        );
    }
}
