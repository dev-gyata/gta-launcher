//! Resource half of the worker protocol. All GPU objects stay on the GPU thread.
// The per-draw caches are keyed by small integer lists: a fast non-cryptographic hash (SipHash was ~9 % of the thread).
use super::{
    bc_decode::{BcKind, decode_bc},
    formats::*,
};
use crate::memory::Memory;
use anyhow::{Result, ensure};
use rustc_hash::FxHashMap as HashMap;
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use wgpu::*;

pub struct Texture {
    pub tex: wgpu::Texture,
    pub format: TextureFormat,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mips: u32,
    pub samples: u32,
    pub dimension: TextureDimension,
    pub decode: Option<BcKind>,
    pub bind: u32,
    pub dxgi: u32,
    pub array_size: u32,
    pub a8: bool,
    pub bytes: u64,
    pub generation: u64,
    decode_generation: Arc<AtomicU64>,
    target_views: RefCell<HashMap<(u32, u32, TextureFormat), TextureView>>,
    mip_passes: RefCell<Vec<(TextureView, BindGroup)>>,
}
pub struct Buffer {
    pub gpu: wgpu::Buffer,
    pub shadow: Vec<u8>,
    pub size: u64,
    pub stride: u32,
    pub bind: u32,
    pub misc: u32,
    pub version: u64,
    pub counter: Option<wgpu::Buffer>,
}
pub struct View {
    pub res: u32,
    pub view: Option<TextureView>,
    pub format: TextureFormat,
    pub dimension: TextureViewDimension,
    pub is_buf: bool,
    pub offset: u64,
    pub size: u64,
    pub desc: Vec<u32>,
    pub counter: Option<wgpu::Buffer>,
}
pub struct State {
    pub kind: u32,
    pub words: Vec<u32>,
    pub sampler: Option<Sampler>,
}
#[derive(Clone)]
pub struct InputElement {
    pub semantic: String,
    pub semantic_hash: u32,
    pub index: u32,
    pub format: u32,
    pub slot: u32,
    pub offset: u32,
    pub class: u32,
    pub step: u32,
}
struct Query {
    kind: u32,
    addr: u64,
    slots: Vec<u32>,
    /// Cleared when the game destroys the query: results still on their way must not be written.
    alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
pub struct Resources {
    pub textures: HashMap<u32, Texture>,
    pub buffers: HashMap<u32, Buffer>,
    pub views: HashMap<u32, View>,
    pub layouts: HashMap<u32, Vec<InputElement>>,
    pub states: HashMap<u32, State>,
    pub query_set: Option<QuerySet>,
    pub active_query: Option<u32>,
    pub next_query: u32,
    queries: HashMap<u32, Query>,
    bc_decode: bool,
    mip_pipelines: HashMap<TextureFormat, RenderPipeline>,
    mip_sampler: Sampler,
}
thread_local! {
    /// Objects (buffers and textures, by D3D object id) that commands recorded since the last submit read or write:
    /// site/wgpu_worker.js usedInEncoder. An upload to one of them submits first (the recorded draws need the old
    /// contents: D3D semantics); an upload to anything else does not interrupt the encoder. GPU thread only.
    static USED_IN_ENCODER: std::cell::RefCell<std::collections::HashSet<u32>> = Default::default();
}
pub fn mark_used(id: u32) {
    if id != 0 {
        USED_IN_ENCODER.with(|u| u.borrow_mut().insert(id));
    }
}
pub fn is_used(id: u32) -> bool {
    USED_IN_ENCODER.with(|u| u.borrow().contains(&id))
}
thread_local! {
    /// Statistics for the fps line: the opcode being executed, submits per opcode and render passes begun.
    pub static CURRENT_OP: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    pub static SUBMITS: std::cell::RefCell<[u32; 64]> = const { std::cell::RefCell::new([0; 64]) };
    pub static PASSES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// "op:count" of the opcodes that submitted since the last call, most first, and the passes begun.
pub fn take_stats() -> (String, u32) {
    let mut v: Vec<(usize, u32)> = SUBMITS.with(|s| {
        let mut s = s.borrow_mut();
        let v = s
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, n)| *n > 0)
            .collect();
        *s = [0; 64];
        v
    });
    v.sort_by(|a, b| b.1.cmp(&a.1));
    let text = v
        .iter()
        .take(6)
        .map(|(op, n)| format!("{op}:{n}"))
        .collect::<Vec<_>>()
        .join(" ");
    (text, PASSES.with(|p| p.replace(0)))
}
pub fn flush(queue: &Queue, encoder: &mut Option<CommandEncoder>) {
    let resolves = record_resolves(encoder); // into this encoder: no command buffer of their own
    if let Some(e) = encoder.take() {
        queue.submit([e.finish()]);
        SUBMITS.with(|s| s.borrow_mut()[CURRENT_OP.with(|o| o.get()) as usize & 63] += 1);
    }
    if let Some((layout, map)) = resolves {
        map_resolves(layout, map);
    }
    let events = PENDING_EVENTS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    if !events.is_empty() {
        queue.on_submitted_work_done(move || {
            for (alive, memory, addr, result, seq) in &events {
                store_if_alive(alive, memory, *addr, *result, *seq);
            }
        });
    }
    USED_IN_ENCODER.with(|u| u.borrow_mut().clear());
}
pub fn encoder<'a>(device: &Device, e: &'a mut Option<CommandEncoder>) -> &'a mut CommandEncoder {
    e.get_or_insert_with(|| device.create_command_encoder(&CommandEncoderDescriptor::default()))
}
impl Texture {
    pub fn mip_size(&self, mip: u32) -> Extent3d {
        Extent3d {
            width: (self.width >> mip).max(1),
            height: (self.height >> mip).max(1),
            depth_or_array_layers: if self.dimension == TextureDimension::D3 {
                (self.depth >> mip).max(1)
            } else {
                1
            },
        }
    }
    pub fn target_view(&self, mip: u32, slice: u32, format: TextureFormat) -> TextureView {
        let key = (mip, slice, format);
        if let Some(view) = self.target_views.borrow().get(&key) {
            return view.clone();
        }
        let view = self.tex.create_view(&TextureViewDescriptor {
            format: Some(format),
            dimension: Some(if self.dimension == TextureDimension::D3 {
                TextureViewDimension::D3
            } else {
                TextureViewDimension::D2
            }),
            base_mip_level: mip,
            mip_level_count: Some(1),
            base_array_layer: if self.dimension == TextureDimension::D3 {
                0
            } else {
                slice
            },
            array_layer_count: if self.dimension == TextureDimension::D3 {
                None
            } else {
                Some(1)
            },
            ..Default::default()
        });
        self.target_views.borrow_mut().insert(key, view.clone());
        view
    }
}
impl Resources {
    pub fn new(device: &Device, _queue: &Queue, bc_decode: bool) -> Self {
        Self {
            textures: HashMap::default(),
            buffers: HashMap::default(),
            views: HashMap::default(),
            layouts: HashMap::default(),
            states: HashMap::default(),
            queries: HashMap::default(),
            query_set: None,
            active_query: None,
            next_query: 0,
            bc_decode,
            mip_pipelines: HashMap::default(),
            mip_sampler: device.create_sampler(&SamplerDescriptor {
                mag_filter: FilterMode::Linear,
                min_filter: FilterMode::Linear,
                address_mode_u: AddressMode::ClampToEdge,
                address_mode_v: AddressMode::ClampToEdge,
                ..Default::default()
            }),
        }
    }
    pub fn query_slot(&mut self) -> Option<u32> {
        let id = self.active_query?;
        // every slot handed out before the last resolving submit is free again (this query's own are not: it started after)
        if QUERY_SLOTS_FREE.with(|f| f.replace(false))
            && self.queries.get(&id).is_some_and(|q| q.slots.is_empty())
        {
            self.next_query = 0;
        }
        if self.next_query >= 4096 {
            return None;
        }
        let n = self.next_query;
        self.next_query += 1;
        self.queries.get_mut(&id)?.slots.push(n);
        Some(n)
    }
    pub fn memory_bytes(&self) -> (u64, u64) {
        (
            self.textures.values().map(|t| t.bytes).sum(),
            self.buffers.values().map(|b| b.gpu.size()).sum(),
        )
    }
    pub fn execute(
        &mut self,
        op: u32,
        p: &[u32],
        memory: &Memory,
        device: &Device,
        queue: &Queue,
        e: &mut Option<CommandEncoder>,
    ) -> Result<bool> {
        match op {
            3 => {
                ensure!(p.len() >= 10, "short texture command");
                let m = map_format(p[7], p[8], self.bc_decode);
                let dim = match p[1] {
                    1 => TextureDimension::D1,
                    3 => TextureDimension::D3,
                    _ => TextureDimension::D2,
                };
                let height = if dim == TextureDimension::D1 { 1 } else { p[3] };
                let depth = if dim == TextureDimension::D3 {
                    p[4]
                } else {
                    p[6]
                };
                let mut usage = TextureUsages::COPY_SRC
                    | TextureUsages::COPY_DST
                    | TextureUsages::TEXTURE_BINDING;
                if p[8] & (BIND_RT | BIND_DS) != 0 {
                    usage |= TextureUsages::RENDER_ATTACHMENT;
                }
                if p[8] & BIND_UAV != 0 {
                    usage |= TextureUsages::STORAGE_BINDING;
                }
                if p[9] > 1 {
                    usage.remove(
                        TextureUsages::COPY_SRC
                            | TextureUsages::COPY_DST
                            | TextureUsages::STORAGE_BINDING,
                    )
                }
                let tex = device.create_texture(&TextureDescriptor {
                    label: Some("D3D texture"),
                    size: Extent3d {
                        width: p[2],
                        height,
                        depth_or_array_layers: depth,
                    },
                    mip_level_count: p[5],
                    sample_count: p[9],
                    dimension: dim,
                    format: m.format,
                    usage,
                    view_formats: &m.views,
                });
                let (bytes, bw, bh) = block_info(m.format);
                let total = (0..p[5])
                    .map(|i| {
                        u64::from((p[2] >> i).max(1).div_ceil(bw))
                            * u64::from((height >> i).max(1).div_ceil(bh))
                            * u64::from(if dim == TextureDimension::D3 {
                                (depth >> i).max(1)
                            } else {
                                depth
                            })
                            * u64::from(bytes)
                            * u64::from(p[9])
                    })
                    .sum();
                self.textures.insert(
                    p[0],
                    Texture {
                        tex,
                        format: m.format,
                        width: p[2],
                        height,
                        depth,
                        mips: p[5],
                        samples: p[9],
                        dimension: dim,
                        decode: m.decode,
                        bind: p[8],
                        dxgi: p[7],
                        array_size: p[6],
                        a8: m.a8,
                        bytes: total,
                        generation: 0,
                        decode_generation: Arc::new(AtomicU64::new(0)),
                        target_views: RefCell::new(HashMap::default()),
                        mip_passes: RefCell::new(Vec::new()),
                    },
                );
            }
            4 => {
                flush(queue, e);
                if let Some(t) = self.textures.remove(&p[0]) {
                    t.decode_generation.store(u64::MAX, Ordering::Release);
                    t.tex.destroy()
                }
                if let Some(b) = self.buffers.remove(&p[0]) {
                    b.gpu.destroy()
                }
                self.views.remove(&p[0]);
                self.layouts.remove(&p[0]);
                self.states.remove(&p[0]);
                if let Some(q) = self.queries.remove(&p[0]) {
                    // its result words belong to the game's query object, which is gone after this command
                    q.alive.store(false, Ordering::Release);
                }
            }
            11 => {
                let size = u64::from(p[1]);
                let mut usage = BufferUsages::COPY_SRC | BufferUsages::COPY_DST;
                if p[2] & 1 != 0 {
                    usage |= BufferUsages::VERTEX
                }
                if p[2] & 2 != 0 {
                    usage |= BufferUsages::INDEX
                }
                if p[2] & 4 != 0 {
                    usage |= BufferUsages::UNIFORM
                }
                if p[2] & (8 | 128) != 0 {
                    usage |= BufferUsages::STORAGE
                }
                if p[3] & 16 != 0 {
                    usage |= BufferUsages::INDIRECT
                }
                let gpu = device.create_buffer(&BufferDescriptor {
                    label: Some("D3D buffer"),
                    size: size.div_ceil(4).max(1) * 4,
                    usage,
                    mapped_at_creation: false,
                });
                self.buffers.insert(
                    p[0],
                    Buffer {
                        gpu,
                        shadow: if p[2] & 4 != 0 {
                            vec![0; size as usize]
                        } else {
                            Vec::new()
                        },
                        size,
                        stride: p[4],
                        bind: p[2],
                        misc: p[3],
                        version: 0,
                        counter: None,
                    },
                );
            }
            12 | 47 => {
                if let Some(b) = self.buffers.get_mut(&p[0]) {
                    let words = super::protocol::as_bytes(&p[3..]);
                    let n = p[2] as usize;
                    ensure!(words.len() >= n, "short buffer upload");
                    let data = &words[..n];
                    if !b.shadow.is_empty() {
                        let a = p[1] as usize;
                        ensure!(a + n <= b.shadow.len(), "buffer upload exceeds shadow");
                        b.shadow[a..a + n].copy_from_slice(data);
                        b.version += 1;
                    }
                    if b.bind & 4 == 0 || b.bind & !4 != 0 {
                        // not after a no-overwrite map (47): the game promises those bytes are unused
                        if op != 47 && is_used(p[0]) {
                            flush(queue, e)
                        }
                        if n % 4 == 0 {
                            if n != 0 {
                                queue.write_buffer(&b.gpu, u64::from(p[1]), data)
                            }
                        } else {
                            // tail bytes: a zero-padded copy (writes are whole words)
                            let mut padded = data.to_vec();
                            padded.resize(n.div_ceil(4) * 4, 0);
                            queue.write_buffer(&b.gpu, u64::from(p[1]), &padded)
                        }
                    }
                }
            }
            13 => {
                if let Some(t) = self.textures.get_mut(&p[0]) {
                    if is_used(p[0]) {
                        flush(queue, e);
                    }
                    let mut data = word_bytes(&p[12..]);
                    data.truncate(p[11] as usize);
                    let (mut w, mut h, depth) = (p[6], p[7], p[8]);
                    let (mut bpr, mut rpi) = (p[9], p[10]);
                    if t.a8 {
                        let mut out = vec![0; (w * h * 4) as usize];
                        for y in 0..h {
                            for x in 0..w {
                                out[((y * w + x) * 4 + 3) as usize] = data[(y * bpr + x) as usize]
                            }
                        }
                        data = out;
                        bpr = w * 4;
                    }
                    if let Some(kind) = t.decode {
                        let ms = t.mip_size(p[1]);
                        w = w.min(ms.width - p[3]);
                        h = h.min(ms.height - p[4]);
                        let out_bpr = w as usize * kind.texel_bytes();
                        let out_slice = out_bpr * h as usize;
                        let src_slice =
                            bpr as usize * if rpi == 0 { p[7].div_ceil(4) } else { rpi } as usize;
                        let mut out = vec![0; out_slice * depth as usize];
                        for z in 0..depth as usize {
                            decode_bc(
                                kind,
                                &data,
                                z * src_slice,
                                bpr as usize,
                                w,
                                h,
                                &mut out[z * out_slice..(z + 1) * out_slice],
                                out_bpr,
                            )?;
                        }
                        data = out;
                        bpr = out_bpr as u32;
                        rpi = h;
                    }
                    queue.write_texture(
                        TexelCopyTextureInfo {
                            texture: &t.tex,
                            mip_level: p[1],
                            origin: Origin3d {
                                x: p[3],
                                y: p[4],
                                z: if t.dimension == TextureDimension::D3 {
                                    p[5]
                                } else {
                                    p[2]
                                },
                            },
                            aspect: TextureAspect::All,
                        },
                        &data,
                        TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(bpr),
                            rows_per_image: Some(rpi),
                        },
                        Extent3d {
                            width: w,
                            height: h,
                            depth_or_array_layers: depth,
                        },
                    );
                    t.generation += 1;
                    t.decode_generation.fetch_add(1, Ordering::Release);
                }
            }
            15 => {
                let mut els = Vec::new();
                for a in p[2..].as_chunks::<7>().0.iter().take(p[1] as usize) {
                    els.push(InputElement {
                        semantic: String::new(),
                        semantic_hash: a[0],
                        index: a[1],
                        format: a[2],
                        slot: a[3],
                        offset: a[4],
                        class: a[5],
                        step: a[6],
                    })
                }
                self.layouts.insert(p[0], els);
            }
            16 => {
                let words = p[2..].to_vec();
                let sampler = if p[1] == 3 {
                    Some(make_sampler(device, &words))
                } else {
                    None
                };
                self.states.insert(
                    p[0],
                    State {
                        kind: p[1],
                        words,
                        sampler,
                    },
                );
            }
            17 | 37 => self.create_view(p, op == 37, device),
            34 => self.copy_region(p, device, queue, e)?,
            35 => {
                if let (Some(s), Some(d)) = (self.textures.get(&p[1]), self.textures.get(&p[0])) {
                    for mip in 0..s.mips.min(d.mips) {
                        let mut extent = s.mip_size(mip);
                        if s.dimension != TextureDimension::D3 {
                            extent.depth_or_array_layers = s.depth;
                        }
                        encoder(device, e).copy_texture_to_texture(
                            TexelCopyTextureInfo {
                                texture: &s.tex,
                                mip_level: mip,
                                origin: Origin3d::ZERO,
                                aspect: TextureAspect::All,
                            },
                            TexelCopyTextureInfo {
                                texture: &d.tex,
                                mip_level: mip,
                                origin: Origin3d::ZERO,
                                aspect: TextureAspect::All,
                            },
                            extent,
                        );
                    }
                } else {
                    self.copy_region(
                        &[p[0], 0, 0, 0, 0, p[1], 0, 0, 0, 0, 0, 0, 0, 0],
                        device,
                        queue,
                        e,
                    )?;
                }
            }
            36 => {
                if let (Some(s), Some(d)) = (self.textures.get(&p[2]), self.textures.get(&p[0])) {
                    let sv = s.target_view(p[3] % s.mips, p[3] / s.mips, s.format);
                    let dv = d.target_view(p[1] % d.mips, p[1] / d.mips, d.format);
                    let at = [Some(RenderPassColorAttachment {
                        view: &sv,
                        depth_slice: None,
                        resolve_target: Some(&dv),
                        ops: Operations {
                            load: LoadOp::Load,
                            store: StoreOp::Discard,
                        },
                    })];
                    drop(encoder(device, e).begin_render_pass(&RenderPassDescriptor {
                        color_attachments: &at,
                        ..Default::default()
                    }));
                }
            }
            40 => self.clear_uav(p, device, queue, e),
            41 => self.generate_mips(p[0], device, e),
            42 => self.readback(p, memory, device, queue, e)?,
            43 => {
                if let (Some(v), Some(b)) = (self.views.get(&p[2]), self.buffers.get(&p[0]))
                    && let Some(c) = &v.counter
                {
                    encoder(device, e).copy_buffer_to_buffer(c, 0, &b.gpu, u64::from(p[1]), 4);
                }
            }
            44 => {
                self.queries.insert(
                    p[0],
                    Query {
                        kind: p[1],
                        addr: u64::from(p[2]) | (u64::from(p[3]) << 32),
                        slots: Vec::new(),
                        alive: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
                    },
                );
                if self.query_set.is_none() {
                    self.query_set = Some(device.create_query_set(&QuerySetDescriptor {
                        label: Some("D3D occlusion queries"),
                        ty: QueryType::Occlusion,
                        count: 4096,
                    }));
                }
            }
            45 => {
                if let Some(q) = self.queries.get_mut(&p[0])
                    && matches!(q.kind, 1 | 5)
                {
                    q.slots.clear();
                    self.active_query = Some(p[0]);
                }
            }
            46 => self.end_query(p, memory, device, queue, e)?,
            _ => return Ok(false),
        }
        let dirty = match op {
            34..=36 => Some(p[0]),
            40 | 41 => self.views.get(&p[0]).map(|v| v.res),
            _ => None,
        };
        if let Some(t) = dirty.and_then(|id| self.textures.get_mut(&id)) {
            t.generation += 1;
        }
        Ok(true)
    }
    fn create_view(&mut self, p: &[u32], uav: bool, device: &Device) {
        let is_buf = p[1] == 1;
        let dim = match p[4] {
            2 => TextureViewDimension::D1,
            3 => TextureViewDimension::D1,
            4 => TextureViewDimension::D2,
            5 => TextureViewDimension::D2Array,
            6 => TextureViewDimension::D2,
            7 => TextureViewDimension::D2Array,
            8 => TextureViewDimension::D3,
            9 => TextureViewDimension::Cube,
            10 => TextureViewDimension::CubeArray,
            _ => TextureViewDimension::D2,
        };
        let mut v = View {
            res: p[2],
            view: None,
            format: map_format(p[3], 0, self.bc_decode).format,
            dimension: dim,
            is_buf,
            offset: 0,
            size: 0,
            desc: p.to_vec(),
            counter: None,
        };
        if is_buf {
            if let Some(b) = self.buffers.get_mut(&p[2]) {
                let stride = if b.stride != 0 { b.stride } else { 4 };
                v.offset = u64::from(p[5]) * u64::from(stride);
                v.size = u64::from(p[6]) * u64::from(stride);
                if uav {
                    let counter = b.counter.get_or_insert_with(|| {
                        device.create_buffer(&BufferDescriptor {
                            label: Some("UAV counter"),
                            size: 16,
                            usage: BufferUsages::STORAGE
                                | BufferUsages::COPY_SRC
                                | BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        })
                    });
                    v.counter = Some(counter.clone());
                }
            }
        } else if let Some(t) = self.textures.get(&p[2]) {
            v.format = if p[3] != 0 && !is_depth(t.format) {
                map_format(p[3], 0, self.bc_decode).format
            } else {
                t.format
            };
            // A cube declaration over fewer than six remaining layers is bound
            // as the worker's empty cube, rather than invalidating an encoder.
            let first_layer = if uav { p[6] } else { p[7] };
            if matches!(
                dim,
                TextureViewDimension::Cube | TextureViewDimension::CubeArray
            ) && t.depth.saturating_sub(first_layer) < 6
            {
                self.views.insert(p[0], v);
                return;
            }
            let mip = p[5].min(t.mips - 1);
            let count = if uav {
                1
            } else {
                if p[6] == 0 || p[6] == u32::MAX {
                    t.mips - mip
                } else {
                    p[6].min(t.mips - mip)
                }
            };
            let first = if uav { p[6] } else { p[7] };
            let layer_count = match dim {
                TextureViewDimension::Cube => 6,
                TextureViewDimension::D2 => 1,
                _ => {
                    if uav {
                        p[7]
                    } else {
                        p[8]
                    }
                }
            };
            let aspect = if is_depth(t.format) {
                if matches!(p[3], 22 | 47) {
                    TextureAspect::StencilOnly
                } else {
                    TextureAspect::DepthOnly
                }
            } else {
                TextureAspect::All
            };
            v.view = Some(t.tex.create_view(&TextureViewDescriptor {
                format: Some(v.format),
                dimension: Some(dim),
                aspect,
                base_mip_level: mip,
                mip_level_count: Some(count),
                base_array_layer: if t.dimension == TextureDimension::D3 {
                    0
                } else {
                    first.min(t.depth - 1)
                },
                array_layer_count: if t.dimension == TextureDimension::D3 {
                    None
                } else {
                    Some(if layer_count == 0 {
                        t.depth - first.min(t.depth - 1)
                    } else {
                        layer_count.min(t.depth - first.min(t.depth - 1))
                    })
                },
                ..Default::default()
            }));
        }
        self.views.insert(p[0], v);
    }
    fn copy_region(
        &self,
        p: &[u32],
        device: &Device,
        queue: &Queue,
        e: &mut Option<CommandEncoder>,
    ) -> Result<()> {
        if let (Some(s), Some(d)) = (self.buffers.get(&p[5]), self.buffers.get(&p[0])) {
            let n = if p[7] != 0 {
                p[11] - p[8]
            } else {
                s.size.min(d.size) as u32
            };
            encoder(device, e).copy_buffer_to_buffer(
                &s.gpu,
                if p[7] != 0 { u64::from(p[8]) } else { 0 },
                &d.gpu,
                u64::from(p[2]),
                u64::from(n & !3),
            );
            return Ok(());
        }
        let (Some(s), Some(d)) = (self.textures.get(&p[5]), self.textures.get(&p[0])) else {
            return Ok(());
        };
        let sm = p[6] % s.mips;
        let dm = p[1] % d.mips;
        let mut extent = s.mip_size(sm);
        let origin = Origin3d {
            x: if p[7] != 0 { p[8] } else { 0 },
            y: if p[7] != 0 { p[9] } else { 0 },
            z: if s.dimension == TextureDimension::D3 {
                if p[7] != 0 { p[10] } else { 0 }
            } else {
                p[6] / s.mips
            },
        };
        let dest = Origin3d {
            x: p[2],
            y: p[3],
            z: if d.dimension == TextureDimension::D3 {
                p[4]
            } else {
                p[1] / d.mips
            },
        };
        if p[7] != 0 {
            extent = Extent3d {
                width: p[11] - p[8],
                height: p[12] - p[9],
                depth_or_array_layers: p[13] - p[10],
            };
        }
        if s.dimension != TextureDimension::D3 {
            extent.depth_or_array_layers = 1;
        }
        if let Some(kind) = d.decode
            && s.decode.is_none()
            && texel_bytes(s.format) == kind.block_bytes() as u32
        {
            let bpr = (extent.width * kind.block_bytes() as u32).div_ceil(256) * 256;
            let rb = read_buffer(device, u64::from(bpr) * u64::from(extent.height));
            encoder(device, e).copy_texture_to_buffer(
                TexelCopyTextureInfo {
                    texture: &s.tex,
                    mip_level: sm,
                    origin,
                    aspect: TextureAspect::All,
                },
                TexelCopyBufferInfo {
                    buffer: &rb,
                    layout: TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(bpr),
                        rows_per_image: Some(extent.height),
                    },
                },
                extent,
            );
            flush(queue, e);
            let ds = d.mip_size(dm);
            let w = (extent.width * 4).min(ds.width - dest.x);
            let h = (extent.height * 4).min(ds.height - dest.y);
            let out_bpr = w as usize * kind.texel_bytes();
            let generation = d.decode_generation.fetch_add(1, Ordering::AcqRel) + 1;
            let token = d.decode_generation.clone();
            let texture = d.tex.clone();
            let submit_queue = queue.clone();
            let mapped = rb.clone();
            rb.slice(..).map_async(MapMode::Read, move |status| {
                // A newer upload wins, and destroying the resource cancels this
                // delayed decode just as the worker's object/generation check.
                if status.is_ok() && token.load(Ordering::Acquire) == generation && w > 0 && h > 0 {
                    let bytes = mapped.slice(..).get_mapped_range().expect("mapped range");
                    let mut out = vec![0; out_bpr * h as usize];
                    match decode_bc(kind, &bytes, 0, bpr as usize, w, h, &mut out, out_bpr) {
                        Ok(()) => submit_queue.write_texture(
                            TexelCopyTextureInfo {
                                texture: &texture,
                                mip_level: dm,
                                origin: dest,
                                aspect: TextureAspect::All,
                            },
                            &out,
                            TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(out_bpr as u32),
                                rows_per_image: Some(h),
                            },
                            Extent3d {
                                width: w,
                                height: h,
                                depth_or_array_layers: 1,
                            },
                        ),
                        Err(error) => crate::emit(&format!("[gpu] BC decode copy: {error:#}")),
                    }
                }
                mapped.unmap();
            });
            return Ok(());
        }
        if s.decode.is_some() || d.decode.is_some() {
            if s.decode.is_none() || d.decode.is_none() {
                return Ok(());
            }
            let ds = d.mip_size(dm);
            let ss = s.mip_size(sm);
            extent.width = extent.width.min(ss.width - origin.x).min(ds.width - dest.x);
            d.decode_generation.fetch_add(1, Ordering::Release);
            extent.height = extent
                .height
                .min(ss.height - origin.y)
                .min(ds.height - dest.y);
        }
        let sb = bc_kind(s.format)
            .map(|k| k.block_bytes() as u32)
            .unwrap_or(0);
        let db = bc_kind(d.format)
            .map(|k| k.block_bytes() as u32)
            .unwrap_or(0);
        if s.format != d.format
            && (sb != 0) != (db != 0)
            && (sb.max(db) == texel_bytes(s.format).max(texel_bytes(d.format)))
        {
            let cw = if sb != 0 {
                extent.width.div_ceil(4)
            } else {
                extent.width
            };
            let ch = if sb != 0 {
                extent.height.div_ceil(4)
            } else {
                extent.height
            };
            let bpr = (cw * sb.max(db)).div_ceil(256) * 256;
            let rb = device.create_buffer(&BufferDescriptor {
                size: u64::from(bpr) * u64::from(ch),
                usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
                mapped_at_creation: false,
                label: Some("BC copy bridge"),
            });
            let layout = TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: Some(ch),
            };
            let enc = encoder(device, e);
            enc.copy_texture_to_buffer(
                TexelCopyTextureInfo {
                    texture: &s.tex,
                    mip_level: sm,
                    origin,
                    aspect: TextureAspect::All,
                },
                TexelCopyBufferInfo {
                    buffer: &rb,
                    layout,
                },
                Extent3d {
                    width: if sb != 0 { cw * 4 } else { cw },
                    height: if sb != 0 { ch * 4 } else { ch },
                    depth_or_array_layers: 1,
                },
            );
            enc.copy_buffer_to_texture(
                TexelCopyBufferInfo {
                    buffer: &rb,
                    layout,
                },
                TexelCopyTextureInfo {
                    texture: &d.tex,
                    mip_level: dm,
                    origin: dest,
                    aspect: TextureAspect::All,
                },
                Extent3d {
                    width: if db != 0 { cw * 4 } else { cw },
                    height: if db != 0 { ch * 4 } else { ch },
                    depth_or_array_layers: 1,
                },
            );
            return Ok(());
        }
        encoder(device, e).copy_texture_to_texture(
            TexelCopyTextureInfo {
                texture: &s.tex,
                mip_level: sm,
                origin,
                aspect: TextureAspect::All,
            },
            TexelCopyTextureInfo {
                texture: &d.tex,
                mip_level: dm,
                origin: dest,
                aspect: TextureAspect::All,
            },
            extent,
        );
        Ok(())
    }
    fn clear_uav(&self, p: &[u32], device: &Device, queue: &Queue, e: &mut Option<CommandEncoder>) {
        let Some(v) = self.views.get(&p[0]) else {
            return;
        };
        if v.is_buf {
            if let Some(b) = self.buffers.get(&v.res) {
                if p[2..6].iter().all(|v| *v == 0) {
                    encoder(device, e).clear_buffer(&b.gpu, 0, None)
                } else {
                    flush(queue, e);
                    let data = (0..b.gpu.size() / 4)
                        .flat_map(|i| p[2 + (i as usize & 3)].to_le_bytes())
                        .collect::<Vec<_>>();
                    queue.write_buffer(&b.gpu, 0, &data);
                }
            }
            return;
        }
        let Some(t) = self.textures.get(&v.res) else {
            return;
        };
        let mip = v.desc[5];
        let ms = t.mip_size(mip);
        let bpt = texel_bytes(t.format);
        if bpt == 0 {
            return;
        }
        flush(queue, e);
        let mut data = vec![0; (ms.width * ms.height * bpt) as usize];
        for pixel in data.chunks_mut(bpt as usize) {
            for (c, word) in pixel.chunks_mut(4).enumerate() {
                if word.len() == 4 {
                    word.copy_from_slice(&p[2 + (c & 3)].to_le_bytes())
                }
            }
        }
        for layer in 0..if t.dimension == TextureDimension::D3 {
            ms.depth_or_array_layers
        } else {
            t.depth
        } {
            queue.write_texture(
                TexelCopyTextureInfo {
                    texture: &t.tex,
                    mip_level: mip,
                    origin: Origin3d {
                        x: 0,
                        y: 0,
                        z: layer,
                    },
                    aspect: TextureAspect::All,
                },
                &data,
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(ms.width * bpt),
                    rows_per_image: Some(ms.height),
                },
                Extent3d {
                    width: ms.width,
                    height: ms.height,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
    fn generate_mips(&mut self, id: u32, device: &Device, e: &mut Option<CommandEncoder>) {
        let Some(v) = self.views.get(&id) else { return };
        let Some(t) = self.textures.get(&v.res) else {
            return;
        };
        if t.mips < 2
            || is_depth(t.format)
            || bc_kind(t.format).is_some()
            || t.dimension == TextureDimension::D3
        {
            return;
        }
        let pl = self.mip_pipelines.entry(t.format).or_insert_with(|| {
            let module = device.create_shader_module(ShaderModuleDescriptor {
                label: Some("worker mip generation"),
                source: ShaderSource::Wgsl(MIP_SHADER.into()),
            });
            device.create_render_pipeline(&RenderPipelineDescriptor {
                label: Some("mip generation"),
                layout: None,
                vertex: VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(ColorTargetState {
                        format: t.format,
                        blend: None,
                        write_mask: ColorWrites::ALL,
                    })],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        });
        if t.mip_passes.borrow().is_empty() {
            let mut passes = t.mip_passes.borrow_mut();
            for layer in 0..t.depth {
                for mip in 1..t.mips {
                    let src = t.target_view(mip - 1, layer, t.format);
                    let dst = t.target_view(mip, layer, t.format);
                    let bg = device.create_bind_group(&BindGroupDescriptor {
                        label: None,
                        layout: &pl.get_bind_group_layout(0),
                        entries: &[
                            BindGroupEntry {
                                binding: 0,
                                resource: BindingResource::TextureView(&src),
                            },
                            BindGroupEntry {
                                binding: 1,
                                resource: BindingResource::Sampler(&self.mip_sampler),
                            },
                        ],
                    });
                    passes.push((dst, bg));
                }
            }
        }
        let passes = t.mip_passes.borrow();
        for (dst, bg) in passes.iter() {
            let at = [Some(RenderPassColorAttachment {
                view: dst,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
            })];
            let mut pass = encoder(device, e).begin_render_pass(&RenderPassDescriptor {
                color_attachments: &at,
                ..Default::default()
            });
            pass.set_pipeline(pl);
            pass.set_bind_group(0, bg, &[]);
            pass.draw(0..3, 0..1);
        }
    }
    fn readback(
        &self,
        p: &[u32],
        memory: &Memory,
        device: &Device,
        queue: &Queue,
        e: &mut Option<CommandEncoder>,
    ) -> Result<()> {
        let addr = u64::from(p[9]) | (u64::from(p[10]) << 32);
        let flag = u64::from(p[15]) | (u64::from(p[16]) << 32);
        if p[13] != 0 {
            let Some(b) = self.buffers.get(&p[0]) else {
                readback_done(memory, flag);
                return Ok(());
            };
            let n = if p[2] != 0 {
                p[6] - p[3]
            } else {
                p[14].min(b.size as u32)
            };
            let rb = read_buffer(device, u64::from(n.div_ceil(4).max(1) * 4));
            encoder(device, e).copy_buffer_to_buffer(
                &b.gpu,
                if p[2] != 0 { u64::from(p[3]) } else { 0 },
                &rb,
                0,
                rb.size(),
            );
            flush(queue, e);
            let completion_memory = memory.clone();
            let mapped = rb.clone();
            rb.slice(..).map_async(MapMode::Read, move |status| {
                if status.is_ok() {
                    let data = mapped.slice(..).get_mapped_range().expect("mapped range");
                    if let Err(error) = completion_memory.write(addr, &data[..n as usize]) {
                        crate::emit(&format!("[gpu] readback: {error:#}"));
                    }
                }
                mapped.unmap();
                readback_done(&completion_memory, flag);
            });
            return Ok(());
        }
        let Some(t) = self.textures.get(&p[0]) else {
            readback_done(memory, flag);
            return Ok(());
        };
        if is_depth(t.format) || t.samples > 1 {
            readback_done(memory, flag);
            return Ok(());
        }
        // A texture decoded on upload holds texels, the game's staging memory is sized for BC blocks: its rows would
        // run past the end of that memory (4 times as many, and wider). There is nothing valid to hand back.
        if t.decode.is_some() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| crate::emit("[gpu] readback of a decoded BC texture skipped"));
            readback_done(memory, flag);
            return Ok(());
        }
        let mip = p[1] % t.mips;
        let mut ms = t.mip_size(mip);
        if p[2] != 0 {
            ms = Extent3d {
                width: p[6] - p[3],
                height: p[7] - p[4],
                depth_or_array_layers: p[8] - p[5],
            };
        }
        let (bytes, bw, bh) = block_info(t.format);
        let rows = ms.height.div_ceil(bh);
        let row_bytes = ms.width.div_ceil(bw) * bytes;
        let bpr = row_bytes.div_ceil(256) * 256;
        // The destination is the game's staging memory, laid out by its own row and slice pitch: rows that are wider,
        // or more rows than a slice holds, would be written over whatever follows it in the game's heap.
        let (row_pitch, slice_pitch) = (p[11], p[12]);
        if row_bytes > row_pitch
            || (slice_pitch != 0 && u64::from(rows) * u64::from(row_pitch) > u64::from(slice_pitch))
        {
            crate::emit(&format!(
                "[gpu] readback refused: {:?} {}x{} needs {rows} rows of {row_bytes} bytes, the game's staging memory has rows of {row_pitch} in slices of {slice_pitch}",
                t.format, ms.width, ms.height
            ));
            readback_done(memory, flag);
            return Ok(());
        }
        let rb = read_buffer(
            device,
            u64::from(bpr) * u64::from(rows) * u64::from(ms.depth_or_array_layers),
        );
        encoder(device, e).copy_texture_to_buffer(
            TexelCopyTextureInfo {
                texture: &t.tex,
                mip_level: mip,
                origin: Origin3d {
                    x: if p[2] != 0 { p[3] } else { 0 },
                    y: if p[2] != 0 { p[4] } else { 0 },
                    z: if t.dimension == TextureDimension::D3 {
                        if p[2] != 0 { p[5] } else { 0 }
                    } else {
                        p[1] / t.mips
                    },
                },
                aspect: TextureAspect::All,
            },
            TexelCopyBufferInfo {
                buffer: &rb,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bpr),
                    rows_per_image: Some(rows),
                },
            },
            Extent3d {
                width: ms.width.div_ceil(bw) * bw,
                height: rows * bh,
                depth_or_array_layers: ms.depth_or_array_layers,
            },
        );
        flush(queue, e);
        let completion_memory = memory.clone();
        let mapped = rb.clone();
        let row_pitch = p[11];
        let slice_pitch = p[12];
        rb.slice(..).map_async(MapMode::Read, move |status| {
            if status.is_ok() {
                let data = mapped.slice(..).get_mapped_range().expect("mapped range");
                for z in 0..ms.depth_or_array_layers {
                    for row in 0..rows {
                        let off = ((z * rows + row) * bpr) as usize;
                        if let Err(error) = completion_memory.write(
                            addr + u64::from(z) * u64::from(slice_pitch)
                                + u64::from(row) * u64::from(row_pitch),
                            &data[off..off + row_bytes as usize],
                        ) {
                            crate::emit(&format!("[gpu] readback: {error:#}"));
                        }
                    }
                }
            }
            mapped.unmap();
            readback_done(&completion_memory, flag);
        });
        Ok(())
    }
    /// site/wgpu_worker.js endQuery: nothing is submitted here. The result is resolved by commands added to the encoder at
    /// its next submit (flush), all ended queries in one buffer; a submit, two buffers and a map per query cost ~27
    /// submits a frame in the open world.
    fn end_query(
        &mut self,
        p: &[u32],
        memory: &Memory,
        device: &Device,
        _queue: &Queue,
        _e: &mut Option<CommandEncoder>,
    ) -> Result<()> {
        let Some(q) = self.queries.get_mut(&p[0]) else {
            return Ok(());
        };
        if self.active_query == Some(p[0]) {
            self.active_query = None;
        }
        let (addr, seq) = (q.addr, p[1]);
        if matches!(q.kind, 1 | 5) {
            let slots = std::mem::take(&mut q.slots);
            match (&self.query_set, slots.is_empty()) {
                (Some(set), false) => PENDING_RESOLVES.with(|l| {
                    l.borrow_mut().push(PendingResolve {
                        alive: q.alive.clone(),
                        memory: memory.clone(),
                        device: device.clone(),
                        set: set.clone(),
                        addr,
                        seq,
                        first: slots[0],
                        count: slots.len() as u32,
                    })
                }),
                _ => query_store(memory, addr, 0, seq),
            }
        } else {
            // Event and timestamp queries complete once the GPU has caught up with the work submitted so far.
            let result = if q.kind == 2 {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos() as u64
            } else {
                1
            };
            PENDING_EVENTS.with(|l| {
                l.borrow_mut()
                    .push((q.alive.clone(), memory.clone(), addr, result, seq))
            });
        }
        Ok(())
    }
}
struct PendingResolve {
    alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
    memory: Memory,
    device: Device,
    set: wgpu::QuerySet,
    addr: u64,
    seq: u32,
    /// One query is active at a time and takes its slots in order: they are consecutive.
    first: u32,
    count: u32,
}
thread_local! {
    static PENDING_RESOLVES: std::cell::RefCell<Vec<PendingResolve>> = const { std::cell::RefCell::new(Vec::new()) };
    static PENDING_EVENTS: std::cell::RefCell<Vec<(std::sync::Arc<std::sync::atomic::AtomicBool>, Memory, u64, u64, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Set by a submit that resolved queries: every slot handed out before it is resolved, so the slots start over.
    static QUERY_SLOTS_FREE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Queries wait for a submit: the GPU thread submits when the ring runs dry so a waiting engine thread gets its answer.
pub fn has_pending_queries() -> bool {
    PENDING_RESOLVES.with(|l| !l.borrow().is_empty())
        || PENDING_EVENTS.with(|l| !l.borrow().is_empty())
}
/// Records the resolves of the queries ended since the last submit at the end of the encoder being submitted.
fn record_resolves(
    e: &mut Option<CommandEncoder>,
) -> Option<(Vec<(PendingResolve, u64)>, wgpu::Buffer)> {
    let list = PENDING_RESOLVES.with(|l| std::mem::take(&mut *l.borrow_mut()));
    if list.is_empty() {
        return None;
    }
    let device = list[0].device.clone();
    let mut bytes = 0u64;
    let layout: Vec<(PendingResolve, u64)> = list
        .into_iter()
        .map(|r| {
            let at = bytes;
            bytes += (u64::from(r.count) * 8).div_ceil(256) * 256; // resolve offsets are 256-aligned
            (r, at)
        })
        .collect();
    let resolved = device.create_buffer(&BufferDescriptor {
        label: Some("occlusion resolve"),
        size: bytes,
        usage: BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let map = read_buffer(&device, bytes);
    let enc = encoder(&device, e);
    for (r, at) in &layout {
        enc.resolve_query_set(&r.set, r.first..r.first + r.count, &resolved, *at);
    }
    enc.copy_buffer_to_buffer(&resolved, 0, &map, 0, bytes);
    QUERY_SLOTS_FREE.with(|f| f.set(true));
    Some((layout, map))
}
fn map_resolves(layout: Vec<(PendingResolve, u64)>, map: wgpu::Buffer) {
    let mapped = map.clone();
    map.slice(..).map_async(MapMode::Read, move |status| {
        let data = status
            .ok()
            .and_then(|()| mapped.slice(..).get_mapped_range().ok());
        for (r, at) in &layout {
            let visible = data.as_ref().is_some_and(|d| {
                d[*at as usize..*at as usize + r.count as usize * 8]
                    .chunks_exact(8)
                    .any(|b| b != [0; 8])
            });
            store_if_alive(
                &r.alive,
                &r.memory,
                r.addr,
                if visible { 65536 } else { 0 },
                r.seq,
            );
        }
        drop(data);
        mapped.unmap();
    });
}
fn word_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}
fn read_buffer(device: &Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&BufferDescriptor {
        label: Some("worker readback"),
        size: size.max(4),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    })
}
pub fn map_read(device: &Device, buffer: &wgpu::Buffer) -> Result<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    buffer.slice(..).map_async(MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device.poll(PollType::wait_indefinitely())?;
    rx.recv()??;
    let data = buffer.slice(..).get_mapped_range()?.to_vec();
    buffer.unmap();
    Ok(data)
}
fn make_sampler(device: &Device, w: &[u32]) -> Sampler {
    let address = |n| match n {
        2 | 5 => AddressMode::MirrorRepeat,
        3 | 4 => AddressMode::ClampToEdge,
        _ => AddressMode::Repeat,
    };
    let filter = w[0];
    let aniso = filter & 0x7f == 0x55;
    let linear = |bit| {
        if aniso || filter & bit != 0 {
            FilterMode::Linear
        } else {
            FilterMode::Nearest
        }
    };
    let min = f32::from_bits(w[11]).max(0.0);
    let max = f32::from_bits(w[12]).clamp(0.0, 32.0).max(min);
    device.create_sampler(&SamplerDescriptor {
        address_mode_u: address(w[1]),
        address_mode_v: address(w[2]),
        address_mode_w: address(w[3]),
        mag_filter: linear(4),
        min_filter: linear(16),
        mipmap_filter: if linear(1) == FilterMode::Linear {
            wgpu::MipmapFilterMode::Linear
        } else {
            wgpu::MipmapFilterMode::Nearest
        },
        lod_min_clamp: min,
        lod_max_clamp: max,
        compare: if filter & 128 != 0 {
            Some(compare(w[6]))
        } else {
            None
        },
        anisotropy_clamp: if aniso { w[5].clamp(1, 16) as u16 } else { 1 },
        ..Default::default()
    })
}
pub fn compare(n: u32) -> CompareFunction {
    match n {
        1 => CompareFunction::Never,
        2 => CompareFunction::Less,
        3 => CompareFunction::Equal,
        4 => CompareFunction::LessEqual,
        5 => CompareFunction::Greater,
        6 => CompareFunction::NotEqual,
        7 => CompareFunction::GreaterEqual,
        _ => CompareFunction::Always,
    }
}
const MIP_SHADER: &str = "@group(0) @binding(0) var src: texture_2d<f32>; @group(0) @binding(1) var smp: sampler; @vertex fn vs(@builtin(vertex_index) i:u32)->@builtin(position) vec4f {var p=array<vec2f,3>(vec2f(-1,-1),vec2f(3,-1),vec2f(-1,3));return vec4f(p[i],0,1);} @fragment fn fs(@builtin(position) pos:vec4f)->@location(0) vec4f {let dst=max(vec2f(1.0),floor(vec2f(textureDimensions(src,0))*0.5));return textureSampleLevel(src,smp,pos.xy/dst,0.0);}";

/// A result that arrives after the game destroyed its query is dropped: the words it would be written to are free
/// (or already someone else's) memory in the game's heap.
fn store_if_alive(
    alive: &std::sync::atomic::AtomicBool,
    memory: &Memory,
    addr: u64,
    result: u64,
    seq: u32,
) {
    if alive.load(Ordering::Acquire) {
        query_store(memory, addr, result, seq);
    } else {
        static LATE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = LATE.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            crate::emit(&format!(
                "[gpu] {n} query results dropped: the query was destroyed before its result arrived"
            ));
        }
    }
}
fn query_store(memory: &Memory, addr: u64, result: u64, seq: u32) {
    let store = || -> Result<()> {
        memory.put64(addr + 8, result)?;
        memory.store(addr, seq)?;
        memory.notify(addr)
    };
    if let Err(error) = store() {
        crate::emit(&format!("[gpu] query completion: {error:#}"));
    }
}

fn readback_done(memory: &Memory, flag: u64) {
    if flag != 0 {
        let _ = memory.store(flag, 0);
        let _ = memory.notify(flag);
    }
}
