//! Render/compute execution and caches, following site/wgpu_worker.js.
// The per-draw caches are keyed by small integer lists: a fast non-cryptographic hash (SipHash was ~9 % of the thread).
use super::{
    formats,
    resources::Resources,
    shaders::{self, Binding, Program, Shader, Sources},
    state::{self, DrawState},
};
use crate::{engine::RunConfig, memory::Memory};
use anyhow::{Result, ensure};
use rustc_hash::FxHashMap as HashMap;
use std::{
    num::NonZeroU64,
    sync::{Arc, Mutex},
};
use wgpu::*;
const CHUNK: u64 = 16 << 20;
#[derive(Clone)]
struct Compiled {
    pipeline: RenderPipeline,
    layouts: [BindGroupLayout; 2],
    attrs: Vec<Vec<VertexAttribute>>,
    steps: Vec<VertexStepMode>,
    strides: Vec<u64>,
}
type CompileResult = Arc<Mutex<Option<Option<Compiled>>>>;
struct Pending(CompileResult);
type CompileJob = (Box<dyn FnOnce() + Send>, CompileResult);
struct Compiler {
    sender: Option<std::sync::mpsc::Sender<CompileJob>>,
    workers: Vec<std::thread::JoinHandle<()>>,
}
impl Compiler {
    fn new() -> Result<Self> {
        let (sender, receiver) = std::sync::mpsc::channel::<CompileJob>();
        let receiver = Arc::new(Mutex::new(receiver));
        let mut workers = Vec::new();
        for i in 0..4 {
            let rx = receiver.clone();
            workers.push(
                std::thread::Builder::new()
                    .name(format!("pg-pipeline-{i}"))
                    .spawn(move || {
                        loop {
                            let job = rx.lock().unwrap().recv();
                            let Ok((job, result)) = job else {
                                break;
                            };
                            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err()
                            {
                                *result.lock().unwrap() = Some(None);
                            }
                        }
                    })?,
            );
        }
        Ok(Self {
            sender: Some(sender),
            workers,
        })
    }
}
impl Drop for Compiler {
    fn drop(&mut self) {
        self.sender.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}
struct UniformRing {
    chunks: Vec<Buffer>,
    chunk: usize,
    offset: u64,
    /// CPU copy of each chunk and the byte range written since the last upload. The per-draw constant copies go here
    /// and reach the GPU with one write per chunk before the next submit (a queue write per draw allocated a staging
    /// buffer each time: a third of the GPU thread; site/wgpu_worker.js mirrors its ring for the same reason).
    mirror: Vec<Vec<u8>>,
    dirty: Vec<(u64, u64)>,
}
impl UniformRing {
    fn upload(&mut self, q: &Queue) {
        for (i, range) in self.dirty.iter_mut().enumerate() {
            if range.1 > range.0 {
                q.write_buffer(
                    &self.chunks[i],
                    range.0,
                    &self.mirror[i][range.0 as usize..range.1 as usize],
                );
                *range = (0, 0);
            }
        }
    }
    fn alloc(&mut self, d: &Device, _q: &Queue, bytes: &[u8]) -> (Buffer, u32, usize) {
        let size = (bytes.len() as u64).div_ceil(256) * 256;
        if self.offset + size > CHUNK {
            self.chunk += 1;
            self.offset = 0;
        }
        if self.chunk == self.chunks.len() {
            self.chunks.push(d.create_buffer(&BufferDescriptor {
                label: Some("constant ring"),
                size: CHUNK,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.mirror.push(vec![0; CHUNK as usize]);
            self.dirty.push((0, 0));
        }
        let b = self.chunks[self.chunk].clone();
        let offset = self.offset;
        self.offset += size;
        self.mirror[self.chunk][offset as usize..offset as usize + bytes.len()]
            .copy_from_slice(bytes);
        let range = &mut self.dirty[self.chunk];
        *range = if range.1 > range.0 {
            (range.0.min(offset), range.1.max(offset + size))
        } else {
            (offset, offset + size)
        };
        (b, offset as u32, self.chunk)
    }
}
pub struct DrawEngine {
    pub state: DrawState,
    pub draws: u64,
    pub skipped: u64,
    pub dispatches: u64,
    compiler: Compiler,
    sources: Sources,
    shaders: HashMap<u32, Shader>,
    pipelines: HashMap<Vec<u32>, Pending>,
    compute: HashMap<String, (ComputePipeline, BindGroupLayout, Arc<Program>)>,
    bgs: HashMap<Vec<u64>, BindGroup>,
    ring: UniformRing,
    zero: Buffer,
    // Simulator fallback is synchronous: reuse only after mapping has finished and been unmapped.
    indirect_readback: Option<Buffer>,
    sampler: Sampler,
    cmp_sampler: Sampler,
    dummy: HashMap<String, TextureView>,
    compute_variants: HashMap<(u32, Vec<Option<TextureFormat>>), Arc<Program>>,
    sampling_variants: HashMap<(usize, Vec<u32>), Arc<Program>>,
    proxies: super::proxies::Proxies,
    /// The render pass draws are recorded into, kept open while the targets stay the same (site/wgpu_worker.js keeps
    /// its pass the same way). A pass per draw loads and stores every attachment each time: on a tile-based GPU that
    /// was ~3,000 full-target round trips a frame. Anything else that uses the encoder ends it first (end_pass).
    open: Option<(wgpu::RenderPass<'static>, PassKey)>,
}
/// Render targets, depth-stencil target (with its read-only flags) and whether the occlusion query set existed.
type PassKey = ([[u32; 4]; 8], [u32; 5], bool);

// Resolve the immediate-context draw packet before shader/layout setup.
fn resolve_indirect_draw(
    packet: &[u32],
    arguments: &wgpu::Buffer,
    device: &Device,
    queue: &Queue,
    encoder: &mut Option<CommandEncoder>,
    staging: &mut Option<Buffer>,
) -> Result<Vec<u32>> {
    ensure!(packet.len() >= 3, "short indirect draw packet");
    let indexed = packet[0] == 4;
    let size = if indexed { 20 } else { 16 };
    let offset = u64::from(packet[2]);
    ensure!(
        offset % 4 == 0 && offset + size <= arguments.size(),
        "indirect draw arguments exceed buffer or are misaligned"
    );
    let readback = staging.get_or_insert_with(|| {
        device.create_buffer(&BufferDescriptor {
            label: Some("emulated indirect draw arguments"),
            size: 20,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
    });
    encoder
        .get_or_insert_with(|| device.create_command_encoder(&Default::default()))
        .copy_buffer_to_buffer(arguments, offset, readback, 0, size);
    // Read the submitted GPU contents, including preceding compute/counter copies, rather than a CPU shadow.
    super::resources::flush(queue, encoder);
    let data = super::resources::map_read(device, readback)?;
    let words = data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect::<Vec<_>>();
    Ok(vec![
        if indexed { 3 } else { 2 },
        words[0],
        words[1],
        words[2],
        if indexed { words[3] } else { 0 },
        words[if indexed { 4 } else { 3 }],
    ])
}

fn fold_base_vertex(reads_vertex_id: bool, base_vertex_supported: bool) -> bool {
    reads_vertex_id || !base_vertex_supported
}

fn folded_binding_offset(
    binding_offset: u32,
    shift: i64,
    base_vertex_supported: bool,
) -> Result<u64> {
    let offset = i64::from(binding_offset) + shift;
    ensure!(
        offset >= 0 || base_vertex_supported,
        "this GPU lacks native base-vertex drawing and this draw requires a negative vertex-buffer \
         binding offset ({offset} bytes); it cannot be emulated safely"
    );
    Ok(offset.max(0) as u64)
}

fn point_sampling_variant(program: &Program, unfilterable: &[u32]) -> Program {
    let mut variant = program.clone();
    static DECLARATIONS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static SAMPLES: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let declarations = DECLARATIONS.get_or_init(|| {
        regex::Regex::new(r"@group\((\d+)u?\)\s*@binding\((\d+)u?\)\s*var\s+(\w+)\s*:").unwrap()
    });
    let samples = SAMPLES.get_or_init(|| {
        regex::Regex::new(r"\b(textureSample\w*|textureGather(?:Compare)?)\s*\(").unwrap()
    });
    let names = declarations
        .captures_iter(&program.text)
        .map(|capture| {
            (
                capture[3].to_string(),
                (
                    capture[1].parse::<u32>().unwrap(),
                    capture[2].parse::<u32>().unwrap(),
                ),
            )
        })
        .collect::<HashMap<_, _>>();
    let mut samplers = Vec::new();
    for sample in samples.captures_iter(&program.text) {
        let start = sample.get(0).unwrap().end();
        let mut arguments = Vec::new();
        let mut argument_start = start;
        let mut nesting = 0;
        // Gather's optional component can itself be a constant expression with nested calls/commas.
        // Split only top-level arguments; textureSample/GatherCompare start with texture, sampler.
        for (relative, character) in program.text[start..].char_indices() {
            let at = start + relative;
            match character {
                '(' | '[' => nesting += 1,
                ')' if nesting == 0 => {
                    arguments.push(program.text[argument_start..at].trim());
                    break;
                }
                ')' | ']' => nesting -= 1,
                ',' if nesting == 0 => {
                    arguments.push(program.text[argument_start..at].trim());
                    argument_start = at + 1;
                    if arguments.len() == 3 {
                        break;
                    }
                }
                _ => {}
            }
        }
        let first = if &sample[1] == "textureGather"
            && arguments
                .first()
                .is_some_and(|argument| !names.contains_key(*argument))
        {
            1
        } else {
            0
        };
        let (Some(texture_name), Some(sampler_name)) =
            (arguments.get(first), arguments.get(first + 1))
        else {
            continue;
        };
        if let Some(texture) = names.get(*texture_name)
            && unfilterable.contains(&texture.1)
            && let Some(sampler) = names.get(*sampler_name)
        {
            samplers.push(*sampler);
        }
    }
    for binding in &mut variant.bindings {
        if binding.kind == "texture" && unfilterable.contains(&binding.binding) {
            binding.sample = TextureSampleType::Float { filterable: false };
        } else if binding.kind == "sampler" && samplers.contains(&(binding.group, binding.binding))
        {
            binding.kind = "sampler-nonfiltering".into();
        }
    }
    variant
        .label
        .push_str(&format!("/point-float32:{unfilterable:?}"));
    variant
}

fn entry(b: &Binding, stage: usize) -> BindGroupLayoutEntry {
    let ty = match b.kind.as_str() {
        "uniform" => BindingType::Buffer {
            ty: BufferBindingType::Uniform,
            has_dynamic_offset: b.binding != 15,
            min_binding_size: None,
        },
        "storage" | "read-only-storage" => BindingType::Buffer {
            ty: BufferBindingType::Storage {
                read_only: b.kind == "read-only-storage",
            },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        "sampler" | "sampler-comparison" => {
            BindingType::Sampler(if b.kind == "sampler-comparison" {
                SamplerBindingType::Comparison
            } else {
                SamplerBindingType::Filtering
            })
        }
        "sampler-nonfiltering" => BindingType::Sampler(SamplerBindingType::NonFiltering),
        "storage-texture" => BindingType::StorageTexture {
            access: if b.ty.contains("read_write") {
                StorageTextureAccess::ReadWrite
            } else if b.ty.contains(", read>") {
                StorageTextureAccess::ReadOnly
            } else {
                StorageTextureAccess::WriteOnly
            },
            format: b.format.unwrap_or(TextureFormat::Rgba8Unorm),
            view_dimension: b.dim,
        },
        _ => BindingType::Texture {
            sample_type: b.sample,
            view_dimension: b.dim,
            multisampled: b.ms,
        },
    };
    BindGroupLayoutEntry {
        binding: b.binding,
        visibility: [
            ShaderStages::VERTEX,
            ShaderStages::FRAGMENT,
            ShaderStages::COMPUTE,
        ][stage],
        ty,
        count: None,
    }
}
impl DrawEngine {
    pub fn new(d: &Device, _q: &Queue, c: &RunConfig) -> Result<Self> {
        Ok(Self {
            state: DrawState::default(),
            draws: 0,
            skipped: 0,
            dispatches: 0,
            sources: Sources::new(c)?,
            compiler: Compiler::new()?,
            shaders: HashMap::default(),
            pipelines: HashMap::default(),
            compute: HashMap::default(),
            bgs: HashMap::default(),
            ring: UniformRing {
                chunks: Vec::new(),
                chunk: 0,
                offset: 0,
                mirror: Vec::new(),
                dirty: Vec::new(),
            },
            zero: d.create_buffer(&BufferDescriptor {
                label: Some("unbound buffer reads zero"),
                size: 65536,
                usage: BufferUsages::STORAGE | BufferUsages::VERTEX | BufferUsages::UNIFORM,
                mapped_at_creation: false,
            }),
            indirect_readback: None,
            sampler: d.create_sampler(&SamplerDescriptor {
                label: Some("unbound sampler"),
                ..Default::default()
            }),
            cmp_sampler: d.create_sampler(&SamplerDescriptor {
                compare: Some(CompareFunction::LessEqual),
                ..Default::default()
            }),
            dummy: HashMap::default(),
            compute_variants: HashMap::default(),
            sampling_variants: HashMap::default(),
            open: None,
            proxies: super::proxies::Proxies::new(),
        })
    }
    /// Fresh chunks avoid overwriting uniforms still read by queued frames. Reclaim after the GPU completes.
    /// Ends the open render pass (dropping it records its end): before the encoder is used for anything else, or submitted.
    /// Also uploads the constants of the draws recorded so far: every submit is preceded by this.
    pub fn end_pass(&mut self, q: &Queue) {
        self.open = None;
        self.ring.upload(q);
    }
    pub fn present(&mut self) {
        // PRESENT submitted all commands that read these ranges. Queue writes in
        // the next frame execute after that submission, so the ranges can be reused.
        self.ring.chunk = 0;
        self.ring.offset = 0;
    }

    #[allow(clippy::too_many_arguments)] // Immediate-context protocol arguments.
    pub fn execute(
        &mut self,
        op: u32,
        p: &[u32],
        _m: &Memory,
        r: &mut Resources,
        d: &Device,
        q: &Queue,
        e: &mut Option<CommandEncoder>,
    ) -> Result<bool> {
        if self.state.execute(op, p) {
            if op == 38 {
                for i in 0..p[2] as usize {
                    let initial = p.get(3 + p[2] as usize + i).copied().unwrap_or(u32::MAX);
                    if initial != u32::MAX
                        && let Some(v) = r.views.get(&p[3 + i])
                        && let Some(b) = &v.counter
                    {
                        super::resources::flush(q, e);
                        q.write_buffer(b, 0, &initial.to_le_bytes());
                    }
                }
            }
            return Ok(true);
        }
        match op {
            14 => {
                let hash = format!("{:08x}{:08x}", p[3], p[2]);
                let sig = (0..p[4] as usize)
                    .map(|i| p[5 + i * 4..9 + i * 4].try_into().unwrap())
                    .collect();
                self.shaders.insert(
                    p[0],
                    Shader {
                        hash,
                        sig,
                        program: None,
                    },
                );
            }
            32 => self.draw(p, r, d, q, e)?,
            39 => self.dispatch(p, r, d, q, e)?,
            _ => return Ok(false),
        }
        Ok(true)
    }
    fn program(&mut self, id: u32, d: &Device, q: &Queue) -> Result<Option<Arc<Program>>> {
        let Some(s) = self.shaders.get_mut(&id) else {
            return Ok(None);
        };
        if s.program.is_none() {
            s.program = self.sources.load(&s.hash, d, q)?.map(Arc::new);
        }
        Ok(s.program.clone())
    }
    fn specialize_sampling(
        &mut self,
        program: Arc<Program>,
        stage: usize,
        resources: &Resources,
        device: &Device,
    ) -> Arc<Program> {
        if device.features().contains(Features::FLOAT32_FILTERABLE) {
            return program;
        }
        let unfilterable = program
            .bindings
            .iter()
            .filter_map(|binding| {
                if binding.kind != "texture"
                    || binding.sample != (TextureSampleType::Float { filterable: true })
                    || binding.ms
                {
                    return None;
                }
                let slot = binding.binding.checked_sub(32)? as usize;
                let id = self.state.srv[stage].get(slot)?;
                let view = resources.views.get(id)?;
                if matches!(
                    view.format,
                    TextureFormat::R32Float | TextureFormat::Rg32Float | TextureFormat::Rgba32Float
                ) || formats::is_depth(view.format)
                {
                    Some(binding.binding)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        if unfilterable.is_empty() {
            return program;
        }
        let key = (Arc::as_ptr(&program) as usize, unfilterable.clone());
        self.sampling_variants.entry(key).or_insert_with(|| {
            let variant = point_sampling_variant(&program, &unfilterable);
            for binding in &variant.bindings {
                if binding.kind == "sampler-nonfiltering" {
                    let slot = binding.binding.saturating_sub(16) as usize;
                    if let Some(id) = self.state.smp[stage].get(slot)
                        && let Some(state) = resources.states.get(id)
                        && state.words[0] & 0x7f != 0 {
                        crate::emit(&format!("[gpu] float32 sampling fallback {} s{slot}: requested linear filtering approximated with nearest (FLOAT32_FILTERABLE unavailable)", program.label));
                    }
                }
            }
            Arc::new(variant)
        }).clone()
    }
    fn dummy_view(&mut self, b: &Binding, d: &Device) -> TextureView {
        let key = format!("{:?}/{:?}/{}", b.dim, b.sample, b.ms);
        if let Some(v) = self.dummy.get(&key) {
            return v.clone();
        }
        let f = match b.sample {
            TextureSampleType::Depth => TextureFormat::Depth32Float,
            TextureSampleType::Uint => TextureFormat::Rgba8Uint,
            TextureSampleType::Sint => TextureFormat::Rgba8Sint,
            _ => TextureFormat::Rgba8Unorm,
        };
        let layers = if matches!(
            b.dim,
            TextureViewDimension::Cube | TextureViewDimension::CubeArray
        ) {
            6
        } else {
            1
        };
        let tex = d.create_texture(&TextureDescriptor {
            label: Some("unbound texture reads zero"),
            size: Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: layers,
            },
            mip_level_count: 1,
            sample_count: if b.ms { 4 } else { 1 },
            dimension: if b.dim == TextureViewDimension::D3 {
                TextureDimension::D3
            } else if b.dim == TextureViewDimension::D1 {
                TextureDimension::D1
            } else {
                TextureDimension::D2
            },
            format: f,
            usage: TextureUsages::TEXTURE_BINDING
                | if b.dim == TextureViewDimension::D1 || b.dim == TextureViewDimension::D3 {
                    TextureUsages::empty()
                } else {
                    TextureUsages::RENDER_ATTACHMENT
                },
            view_formats: &[],
        });
        let v = tex.create_view(&TextureViewDescriptor {
            dimension: Some(b.dim),
            ..Default::default()
        });
        self.dummy.insert(key, v.clone());
        v
    }
    #[allow(clippy::too_many_arguments)] // Mirrors stageBindGroup in the worker.
    fn group(
        &mut self,
        stage: usize,
        group: u32,
        prog: &Program,
        layout: &BindGroupLayout,
        r: &Resources,
        d: &Device,
        q: &Queue,
        encoder: &mut Option<CommandEncoder>,
    ) -> Option<(BindGroup, Vec<u32>)> {
        enum Owned {
            Buffer(Buffer, u64, u64),
            Sampler(Sampler),
            Texture(TextureView),
        }
        let mut owned = Vec::new();
        let mut bindings = Vec::new();
        let mut dyns = Vec::new();
        let mut key = vec![stage as u64, group as u64];
        key.extend(prog.label.bytes().map(u64::from));
        for b in prog.bindings.iter().filter(|b| b.group == group) {
            bindings.push(b.binding);
            match b.kind.as_str() {
                "uniform" => {
                    if b.binding == 15 {
                        owned.push(Owned::Buffer(
                            prog.consts.clone()?,
                            0,
                            prog.consts.as_ref()?.size(),
                        ));
                    } else {
                        let pack = prog.pack.as_ref()?;
                        let mut bytes = vec![0; pack.size];
                        for m in &pack.members {
                            let cb = self.state.cb[stage][m.binding as usize];
                            if let Some(buf) = r.buffers.get(&cb[0]) {
                                let off = cb[1] as usize * 16;
                                let num = if cb[2] > 0 {
                                    cb[2] as usize * 16
                                } else {
                                    m.size
                                };
                                {
                                    let shadow = &buf.shadow;
                                    let n = m.size.min(num).min(shadow.len().saturating_sub(off));
                                    if n > 0 {
                                        bytes[m.offset..m.offset + n]
                                            .copy_from_slice(&shadow[off..off + n]);
                                    }
                                }
                            }
                        }
                        let (buf, offset, chunk) = self.ring.alloc(d, q, &bytes);
                        dyns.push(offset);
                        key.push(chunk as u64);
                        owned.push(Owned::Buffer(buf, 0, pack.size as u64));
                    }
                }
                "sampler" | "sampler-comparison" | "sampler-nonfiltering" => {
                    let id = self.state.smp[stage][b.binding.saturating_sub(16) as usize];
                    key.push(id as u64);
                    let cmp = b.kind == "sampler-comparison";
                    let s = r
                        .states
                        .get(&id)
                        .filter(|s| (s.words[0] & 128 != 0) == cmp)
                        .and_then(|s| {
                            if b.kind == "sampler-nonfiltering" {
                                s.nonfiltering_sampler.clone()
                            } else {
                                s.sampler.clone()
                            }
                        })
                        .unwrap_or_else(|| {
                            if cmp {
                                self.cmp_sampler.clone()
                            } else {
                                self.sampler.clone()
                            }
                        });
                    owned.push(Owned::Sampler(s));
                }
                "texture" | "storage-texture" => {
                    let slot = if b.kind == "texture" {
                        b.binding.saturating_sub(32)
                    } else {
                        b.binding.saturating_sub(160)
                    } as usize;
                    let id = if b.kind == "texture" {
                        self.state.srv[stage][slot]
                    } else {
                        self.state.uav[stage][slot]
                    };
                    key.push(id as u64);
                    if let Some(view) = r.views.get(&id) {
                        super::resources::mark_used(view.res);
                    }
                    let v = if b.kind == "texture" {
                        self.proxies.view(id, b, r, d, encoder, &mut self.open)
                    } else {
                        Some(r.views.get(&id)?.view.clone()?)
                    }
                    .unwrap_or_else(|| self.dummy_view(b, d));
                    owned.push(Owned::Texture(v));
                }
                "storage" | "read-only-storage" => {
                    let counter = b.binding >= 176;
                    let uav = b.binding >= 160;
                    let slot = b.binding.saturating_sub(if counter {
                        176
                    } else if uav {
                        160
                    } else {
                        32
                    }) as usize;
                    let id = if uav {
                        self.state.uav[stage][slot]
                    } else {
                        self.state.srv[stage][slot]
                    };
                    key.push(id as u64);
                    let view = r.views.get(&id);
                    if let Some(v) = view {
                        super::resources::mark_used(v.res);
                    }
                    let buf = view.and_then(|v| r.buffers.get(&v.res));
                    let buffer = if counter {
                        view.and_then(|v| v.counter.clone())
                    } else {
                        buf.map(|b| b.gpu.clone())
                    }
                    .unwrap_or_else(|| self.zero.clone());
                    let requested = if counter {
                        0
                    } else {
                        view.map_or(0, |v| v.offset)
                    };
                    let off = if requested % 256 == 0 { requested } else { 0 };
                    let size = if off > 0 {
                        view.map_or(buffer.size() - off, |v| {
                            if v.size > 0 {
                                v.size.min(buffer.size() - off)
                            } else {
                                buffer.size() - off
                            }
                        })
                    } else {
                        buffer.size()
                    };
                    key.push(off);
                    owned.push(Owned::Buffer(buffer, off, size));
                }
                _ => return None,
            }
        }
        // Layout identity is encoded by program stage and its rewritten storage formats.
        for b in &prog.bindings {
            key.push(b.binding as u64);
            if let Some(f) = b.format {
                key.extend(format!("{f:?}").bytes().map(u64::from));
            }
        }
        let bg = if let Some(bg) = self.bgs.get(&key) {
            bg.clone()
        } else {
            let entries = owned
                .iter()
                .enumerate()
                .map(|(i, o)| BindGroupEntry {
                    binding: bindings[i],
                    resource: match o {
                        Owned::Buffer(b, off, size) => BindingResource::Buffer(BufferBinding {
                            buffer: b,
                            offset: *off,
                            size: NonZeroU64::new(*size),
                        }),
                        Owned::Sampler(s) => BindingResource::Sampler(s),
                        Owned::Texture(t) => BindingResource::TextureView(t),
                    },
                })
                .collect::<Vec<_>>();
            let bg = d.create_bind_group(&BindGroupDescriptor {
                label: Some(&prog.label),
                layout,
                entries: &entries,
            });
            if self.bgs.len() > 24000 {
                self.bgs.clear();
            }
            self.bgs.insert(key, bg.clone());
            bg
        };
        Some((bg, dyns))
    }
    fn draw(
        &mut self,
        p: &[u32],
        r: &mut Resources,
        d: &Device,
        q: &Queue,
        e: &mut Option<CommandEncoder>,
    ) -> Result<()> {
        let resolved;
        let p = if p[0] >= 4 && (!r.indirect_execution || !r.base_vertex_supported) {
            let Some(arguments) = r.buffers.get(&p[1]).map(|b| b.gpu.clone()) else {
                self.skipped += 1;
                return Ok(());
            };
            self.end_pass(q);
            resolved = resolve_indirect_draw(p, &arguments, d, q, e, &mut self.indirect_readback)?;
            resolved.as_slice()
        } else {
            p
        };
        let Some(v) = self.program(self.state.shader[0], d, q)? else {
            self.skipped += 1;
            return Ok(());
        };
        let pixel = self.program(self.state.shader[1], d, q)?;
        if self.state.shader[1] != 0 && pixel.is_none() {
            self.skipped += 1;
            return Ok(());
        }
        let v = self.specialize_sampling(v, 0, r, d);
        let pixel = pixel.map(|program| self.specialize_sampling(program, 1, r, d));
        let Some(vs) = self.shaders.get(&self.state.shader[0]) else {
            return Ok(());
        };
        let elements = r
            .layouts
            .get(&self.state.layout)
            .cloned()
            .unwrap_or_default();
        let mut colors = Vec::new();
        let mut formats_list = Vec::new();
        let mut width = 1;
        let mut height = 1;
        let mut samples = 1;
        for target in &self.state.rt {
            if let Some(t) = r.textures.get(&target[0]) {
                let f = if target[3] != 0 {
                    formats::map_format(target[3], 32, t.decode.is_some()).format
                } else {
                    t.format
                };
                // the view is made when a pass begins on these targets, not for every draw
                colors.push(Some((target[0], target[1], target[2], f)));
                formats_list.push(Some(f));
                width = (t.width >> target[1]).max(1);
                height = (t.height >> target[1]).max(1);
                samples = t.samples;
            } else {
                colors.push(None);
                formats_list.push(None);
            }
        }
        while colors.last().is_some_and(Option::is_none) {
            colors.pop();
            formats_list.pop();
        }
        let depth = r.textures.get(&self.state.ds[0]);
        let depth_stencil_present = depth.is_some_and(|t| formats::has_stencil(t.format));
        let depth_present = depth.is_some();
        if colors.is_empty() {
            if let Some(t) = depth {
                width = (t.width >> self.state.ds[1]).max(1);
                height = (t.height >> self.state.ds[1]).max(1);
                samples = t.samples;
            } else {
                self.skipped += 1;
                return Ok(());
            }
        }
        let mut key = vec![
            self.state.shader[0],
            self.state.shader[1],
            self.state.layout,
            self.state.topo,
            self.state.ib[1],
            self.state.blend,
            self.state.depth,
            self.state.raster,
            self.state.ds[4],
            samples,
        ];
        key.extend(self.state.vb.iter().map(|v| v[1]));
        key.extend(v.label.bytes().map(u32::from));
        key.push(u32::MAX);
        if let Some(pixel) = &pixel {
            key.extend(pixel.label.bytes().map(u32::from));
        }
        key.extend(
            format!("{formats_list:?}/{:?}", depth.map(|t| t.format))
                .bytes()
                .map(u32::from),
        );
        if !self.pipelines.contains_key(&key) {
            let mut attrs = Vec::<Vec<VertexAttribute>>::new();
            let mut steps = Vec::new();
            for el in &elements {
                let Some(sig) = vs
                    .sig
                    .iter()
                    .find(|sig| sig[0] == el.semantic_hash && sig[1] == el.index)
                else {
                    continue;
                };
                let Some(format) = formats::vertex_format(el.format) else {
                    continue;
                };
                let slot = el.slot as usize;
                while attrs.len() <= slot {
                    attrs.push(Vec::new());
                    steps.push(VertexStepMode::Vertex);
                }
                attrs[slot].push(VertexAttribute {
                    format,
                    offset: el.offset as u64,
                    shader_location: sig[2],
                });
                steps[slot] = if el.class == 1 {
                    VertexStepMode::Instance
                } else {
                    VertexStepMode::Vertex
                };
            }
            let strides = (0..attrs.len())
                .map(|i| self.state.vb[i][1] as u64)
                .collect::<Vec<_>>();
            let blend = r.states.get(&self.state.blend).map(|s| s.words.clone());
            let ds = r.states.get(&self.state.depth).map(|s| s.words.clone());
            let raster = r.states.get(&self.state.raster).map(|s| s.words.clone());
            let ro_depth = self.state.ds[4] & 1 != 0;
            let ro_stencil = self.state.ds[4] & 2 != 0;
            let ds_format = depth.map(|t| t.format);
            let topo = self.state.topo;
            let stripfmt = self.state.ib[1];
            let has_ib = self.state.ib[0] != 0;
            let d = d.clone();
            let v = v.clone();
            let pixel = pixel.clone();
            let result = Arc::new(Mutex::new(None));
            let result2 = result.clone();
            let formats = formats_list.clone();
            self.compiler
                .sender
                .as_ref()
                .unwrap()
                .send((
                    Box::new(move || {
                        let bgls = std::array::from_fn(|i| {
                            let bindings: &[Binding] = if i == 0 {
                                v.bindings.as_slice()
                            } else {
                                pixel.as_ref().map_or(&[], |p| p.bindings.as_slice())
                            };
                            let entries = bindings
                                .iter()
                                .filter(|b| b.group == i as u32)
                                .map(|b| entry(b, i))
                                .collect::<Vec<_>>();
                            d.create_bind_group_layout(&BindGroupLayoutDescriptor {
                                label: None,
                                entries: &entries,
                            })
                        });
                        let layout = d.create_pipeline_layout(&PipelineLayoutDescriptor {
                            label: None,
                            bind_group_layouts: &[Some(&bgls[0]), Some(&bgls[1])],
                            immediate_size: 0,
                        });
                        let alpha = blend.as_ref().is_some_and(|w| w[0] != 0);
                        let (vt, pt) = shaders::variants(
                            &v,
                            pixel.as_deref(),
                            d.limits().max_inter_stage_shader_variables,
                            alpha && samples == 1,
                        );
                        let vm = d.create_shader_module(ShaderModuleDescriptor {
                            label: Some(&v.label),
                            source: ShaderSource::Wgsl(vt.into()),
                        });
                        let pm = pt.map(|text| {
                            d.create_shader_module(ShaderModuleDescriptor {
                                label: pixel.as_ref().map(|p| p.label.as_str()),
                                source: ShaderSource::Wgsl(text.into()),
                            })
                        });
                        let buffers = attrs
                            .iter()
                            .enumerate()
                            .map(|(i, a)| VertexBufferLayout {
                                array_stride: strides[i],
                                step_mode: steps[i],
                                attributes: a,
                            })
                            .collect::<Vec<_>>();
                        let targets = formats
                            .iter()
                            .enumerate()
                            .map(|(i, f)| {
                                f.map(|format| {
                                    let mut t = ColorTargetState {
                                        format,
                                        blend: None,
                                        write_mask: ColorWrites::ALL,
                                    };
                                    if !pixel
                                        .as_ref()
                                        .is_some_and(|p| p.outputs.contains(&(i as u32)))
                                    {
                                        t.write_mask = ColorWrites::empty();
                                    } else if let Some(w) = &blend {
                                        let rt = if w[1] != 0 { i } else { 0 };
                                        let q = 2 + rt * 8;
                                        if w.len() > q + 7 {
                                            t.write_mask =
                                                ColorWrites::from_bits_truncate(w[q + 7]);
                                            if w[q] != 0 {
                                                t.blend = Some(BlendState {
                                                    color: BlendComponent {
                                                        src_factor: state::blend_factor(w[q + 1]),
                                                        dst_factor: state::blend_factor(w[q + 2]),
                                                        operation: state::blend_op(w[q + 3]),
                                                    },
                                                    alpha: BlendComponent {
                                                        src_factor: state::blend_factor(w[q + 4]),
                                                        dst_factor: state::blend_factor(w[q + 5]),
                                                        operation: state::blend_op(w[q + 6]),
                                                    },
                                                });
                                            }
                                        }
                                    }
                                    t
                                })
                            })
                            .collect::<Vec<_>>();
                        let depth_stencil = ds_format.map(|format| {
                            let mut st = DepthStencilState {
                                format,
                                depth_write_enabled: Some(false),
                                depth_compare: Some(CompareFunction::Always),
                                stencil: StencilState::default(),
                                bias: DepthBiasState::default(),
                            };
                            if let Some(w) = &ds {
                                if w[0] != 0 {
                                    st.depth_write_enabled = Some(w[1] == 1 && !ro_depth);
                                    st.depth_compare = Some(state::compare(w[2]));
                                }
                                if formats::has_stencil(format) && w[3] != 0 {
                                    st.stencil = StencilState {
                                        front: StencilFaceState {
                                            fail_op: state::stencil(w[5]),
                                            depth_fail_op: state::stencil(w[6]),
                                            pass_op: state::stencil(w[7]),
                                            compare: state::compare(w[8]),
                                        },
                                        back: StencilFaceState {
                                            fail_op: state::stencil(w[9]),
                                            depth_fail_op: state::stencil(w[10]),
                                            pass_op: state::stencil(w[11]),
                                            compare: state::compare(w[12]),
                                        },
                                        read_mask: w[4] & 255,
                                        write_mask: if ro_stencil { 0 } else { (w[4] >> 8) & 255 },
                                    };
                                }
                            }
                            if let Some(w) = &raster {
                                st.bias = DepthBiasState {
                                    constant: w[3] as i32,
                                    slope_scale: f32::from_bits(w[5]),
                                    clamp: f32::from_bits(w[4]),
                                };
                            }
                            st
                        });
                        let topology = match topo {
                            1 => PrimitiveTopology::PointList,
                            2 => PrimitiveTopology::LineList,
                            3 => PrimitiveTopology::LineStrip,
                            5 => PrimitiveTopology::TriangleStrip,
                            _ => PrimitiveTopology::TriangleList,
                        };
                        let primitive = PrimitiveState {
                            topology,
                            strip_index_format: if has_ib
                                && matches!(
                                    topology,
                                    PrimitiveTopology::LineStrip | PrimitiveTopology::TriangleStrip
                                ) {
                                Some(if stripfmt == 57 {
                                    IndexFormat::Uint16
                                } else {
                                    IndexFormat::Uint32
                                })
                            } else {
                                None
                            },
                            front_face: if raster.as_ref().is_some_and(|w| w[2] != 0) {
                                FrontFace::Ccw
                            } else {
                                FrontFace::Cw
                            },
                            cull_mode: raster.as_ref().map_or(Some(Face::Back), |w| match w[1] {
                                2 => Some(Face::Front),
                                3 => Some(Face::Back),
                                _ => None,
                            }),
                            ..Default::default()
                        };
                        let pipeline = d.create_render_pipeline(&RenderPipelineDescriptor {
                            label: Some(&v.label),
                            layout: Some(&layout),
                            vertex: VertexState {
                                module: &vm,
                                entry_point: Some("main"),
                                buffers: &buffers.iter().cloned().map(Some).collect::<Vec<_>>(),
                                compilation_options: Default::default(),
                            },
                            fragment: pm.as_ref().map(|pm| FragmentState {
                                module: pm,
                                entry_point: Some("main"),
                                targets: &targets,
                                compilation_options: Default::default(),
                            }),
                            primitive,
                            depth_stencil,
                            multisample: MultisampleState {
                                count: samples,
                                alpha_to_coverage_enabled: alpha && samples > 1,
                                ..Default::default()
                            },
                            multiview_mask: None,
                            cache: None,
                        });
                        *result2.lock().unwrap() = Some(Some(Compiled {
                            pipeline,
                            layouts: bgls,
                            attrs,
                            steps,
                            strides,
                        }));
                    }),
                    result.clone(),
                ))
                .map_err(|_| anyhow::anyhow!("pipeline compiler closed"))?;
            self.pipelines.insert(key.clone(), Pending(result));
            self.skipped += 1;
            return Ok(());
        }
        let compiled = self.pipelines.get(&key).unwrap().0.lock().unwrap().clone();
        let Some(Some(pl)) = compiled else {
            self.skipped += 1;
            return Ok(());
        };
        let Some(g0) = self.group(0, 0, &v, &pl.layouts[0], r, d, q, e) else {
            self.skipped += 1;
            return Ok(());
        };
        let g1 = if let Some(p) = pixel.as_ref() {
            self.group(1, 1, p, &pl.layouts[1], r, d, q, e)
        } else {
            Some((
                d.create_bind_group(&BindGroupDescriptor {
                    label: None,
                    layout: &pl.layouts[1],
                    entries: &[],
                }),
                vec![],
            ))
        };
        let Some(g1) = g1 else {
            self.skipped += 1;
            return Ok(());
        };
        let indexed = p[0] == 4 || (p[0] < 4 && p[0] & 1 != 0);
        let mut count = p[1];
        let mut inst = p[2];
        let fold_vertex = fold_base_vertex(v.vid, r.base_vertex_supported);
        let fold_instance = v.iid || !r.base_vertex_supported;
        let first = if indexed || fold_vertex { 0 } else { p[3] };
        let firstinst = if fold_instance { 0 } else { p[5] };
        let mut vertex = Vec::new();
        for i in 0..pl.attrs.len() {
            let vb = self.state.vb[i];
            super::resources::mark_used(vb[0]);
            let buf = r
                .buffers
                .get(&vb[0])
                .map(|b| b.gpu.clone())
                .unwrap_or_else(|| self.zero.clone());
            let shift = if pl.steps[i] == VertexStepMode::Instance {
                if fold_instance {
                    p[5] as i64 * vb[1] as i64
                } else {
                    0
                }
            } else if fold_vertex {
                (if indexed {
                    p[4] as i32 as i64
                } else {
                    p[3] as i64
                }) * vb[1] as i64
            } else {
                0
            };
            let off = folded_binding_offset(vb[2], shift, r.base_vertex_supported)?;
            let available = buf.size().saturating_sub(off);
            let last = pl.attrs[i]
                .iter()
                .map(|a| a.offset + a.format.size())
                .max()
                .unwrap_or(0);
            let n = if available < last {
                0
            } else {
                (available - last)
                    .checked_div(pl.strides[i])
                    .map(|n| (n + 1).min(u32::MAX as u64) as u32)
                    .unwrap_or(u32::MAX)
            };
            if pl.steps[i] == VertexStepMode::Instance {
                inst = inst.min(n.saturating_sub(firstinst));
            } else if !indexed {
                count = count.min(n.saturating_sub(first));
            }
            if off >= buf.size() {
                self.skipped += 1;
                return Ok(());
            }
            vertex.push((buf, off));
        }
        super::resources::mark_used(self.state.ib[0]);
        let ib = r.buffers.get(&self.state.ib[0]).map(|b| b.gpu.clone());
        let ifmt = if self.state.ib[1] == 57 {
            IndexFormat::Uint16
        } else {
            IndexFormat::Uint32
        };
        if indexed {
            let Some(ib) = &ib else {
                self.skipped += 1;
                return Ok(());
            };
            let available = ((ib.size().saturating_sub(self.state.ib[2] as u64))
                / if ifmt == IndexFormat::Uint16 { 2 } else { 4 })
                as u32;
            count = count.min(available.saturating_sub(p[3]));
        }
        if count == 0 || inst == 0 {
            self.skipped += 1;
            return Ok(());
        }
        let query = r.query_slot();
        let enc =
            e.get_or_insert_with(|| d.create_command_encoder(&CommandEncoderDescriptor::default()));
        let pass_key: PassKey = (self.state.rt, self.state.ds, r.query_set.is_some());
        if self.open.as_ref().map(|o| o.1) != Some(pass_key) {
            self.open = None;
            let color_views: Vec<Option<TextureView>> = colors
                .iter()
                .map(|c| {
                    let (id, mip, slice, format) = (*c)?;
                    Some(
                        r.textures
                            .get(&id)?
                            .tex
                            .create_view(&TextureViewDescriptor {
                                format: Some(format),
                                dimension: Some(TextureViewDimension::D2),
                                base_mip_level: mip,
                                mip_level_count: Some(1),
                                base_array_layer: slice,
                                array_layer_count: Some(1),
                                ..Default::default()
                            }),
                    )
                })
                .collect();
            let depthview = if depth_present {
                r.textures.get(&self.state.ds[0]).map(|t| {
                    t.tex.create_view(&TextureViewDescriptor {
                        dimension: Some(TextureViewDimension::D2),
                        base_mip_level: self.state.ds[1],
                        mip_level_count: Some(1),
                        base_array_layer: self.state.ds[2],
                        array_layer_count: Some(1),
                        ..Default::default()
                    })
                })
            } else {
                None
            };
            let attachments = color_views
                .iter()
                .map(|v| {
                    v.as_ref().map(|view| RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: Operations {
                            load: LoadOp::Load,
                            store: StoreOp::Store,
                        },
                    })
                })
                .collect::<Vec<_>>();
            let ds_attachment = depthview
                .as_ref()
                .map(|view| RenderPassDepthStencilAttachment {
                    view,
                    depth_ops: if self.state.ds[4] & 1 == 0 {
                        Some(Operations {
                            load: LoadOp::Load,
                            store: StoreOp::Store,
                        })
                    } else {
                        None
                    },
                    stencil_ops: if depth_stencil_present && self.state.ds[4] & 2 == 0 {
                        Some(Operations {
                            load: LoadOp::Load,
                            store: StoreOp::Store,
                        })
                    } else {
                        None
                    },
                });
            let pass = enc
                .begin_render_pass(&RenderPassDescriptor {
                    multiview_mask: None,
                    label: None,
                    color_attachments: &attachments,
                    depth_stencil_attachment: ds_attachment,
                    occlusion_query_set: r.query_set.as_ref(),
                    timestamp_writes: None,
                })
                .forget_lifetime();
            super::resources::PASSES.with(|p| p.set(p.get() + 1));
            self.open = Some((pass, pass_key));
        }
        let pass = &mut self.open.as_mut().unwrap().0;
        pass.set_pipeline(&pl.pipeline);
        pass.set_bind_group(0, &g0.0, &g0.1);
        pass.set_bind_group(1, &g1.0, &g1.1);
        for (i, (buf, off)) in vertex.iter().enumerate() {
            pass.set_vertex_buffer(i as u32, buf.slice(*off..));
        }
        if indexed {
            pass.set_index_buffer(ib.as_ref().unwrap().slice(self.state.ib[2] as u64..), ifmt);
        }
        // The pass outlives this draw: state a draw does not set must not be inherited from the previous one.
        if let Some(vp) = self.state.viewport {
            pass.set_viewport(vp[0], vp[1], vp[2].max(1.), vp[3].max(1.), vp[4], vp[5]);
        } else {
            pass.set_viewport(0., 0., width as f32, height as f32, 0., 1.);
        }
        let scissors = self.state.scissor.filter(|_| {
            r.states
                .get(&self.state.raster)
                .is_some_and(|r| r.words[7] != 0)
        });
        if let Some(sc) = scissors {
            let x = sc[0].min(width);
            let y = sc[1].min(height);
            pass.set_scissor_rect(
                x,
                y,
                sc[2].max(x).min(width) - x,
                sc[3].max(y).min(height) - y,
            );
        } else {
            pass.set_scissor_rect(0, 0, width, height);
        }
        pass.set_blend_constant(Color {
            r: self.state.factor[0] as f64,
            g: self.state.factor[1] as f64,
            b: self.state.factor[2] as f64,
            a: self.state.factor[3] as f64,
        });
        pass.set_stencil_reference(self.state.stencil_ref);
        if let Some(slot) = query {
            pass.begin_occlusion_query(slot);
        }
        if p[0] >= 4 {
            super::resources::mark_used(p[1]);
            if let Some(args) = r.buffers.get(&p[1]).map(|b| &b.gpu) {
                if p[0] == 4 {
                    pass.draw_indexed_indirect(args, p[2] as u64)
                } else {
                    pass.draw_indirect(args, p[2] as u64)
                }
            }
        } else if indexed {
            pass.draw_indexed(
                p[3]..p[3] + count,
                if fold_vertex { 0 } else { p[4] as i32 },
                firstinst..firstinst + inst,
            );
        } else {
            pass.draw(first..first + count, firstinst..firstinst + inst);
        }
        if query.is_some() {
            pass.end_occlusion_query();
        }
        for target in self
            .state
            .rt
            .iter()
            .map(|t| t[0])
            .chain(std::iter::once(self.state.ds[0]))
        {
            super::resources::mark_used(target);
            if let Some(t) = r.textures.get_mut(&target) {
                t.generation += 1;
            }
        }
        self.draws += 1;
        Ok(())
    }
    fn dispatch(
        &mut self,
        p: &[u32],
        r: &mut Resources,
        d: &Device,
        q: &Queue,
        e: &mut Option<CommandEncoder>,
    ) -> Result<()> {
        let id = self.state.shader[2];
        let Some(shared) = self.program(id, d, q)? else {
            self.skipped += 1;
            return Ok(());
        };
        // The WGSL is rewritten for the formats of the bound storage textures and parsed again: once per (shader,
        // formats), not per dispatch (the parse was a third of the GPU thread).
        let formats: Vec<Option<TextureFormat>> = shared
            .bindings
            .iter()
            .filter(|b| b.kind == "storage-texture")
            .map(|b| {
                r.views
                    .get(&self.state.uav[2][b.binding.saturating_sub(160) as usize])
                    .and_then(|v| r.textures.get(&v.res))
                    .map(|t| t.format)
            })
            .collect();
        let variant_key = (id, formats);
        if let Some(cached) = self.compute_variants.get(&variant_key) {
            return self.dispatch_program(cached.clone(), p, r, d, q, e);
        }
        let mut prog = (*shared).clone();
        for b in prog.bindings.clone() {
            if b.kind == "storage-texture" {
                let slot = b.binding.saturating_sub(160) as usize;
                if let Some(t) = r
                    .views
                    .get(&self.state.uav[2][slot])
                    .and_then(|v| r.textures.get(&v.res))
                    && b.format != Some(t.format)
                {
                    let name = format!("{:?}", t.format).to_lowercase();
                    let pattern = regex::Regex::new(&format!(
                        r"(@binding\({}u?\)\s*var\s+\w+\s*:\s*texture_storage_\w+<)[^,>]+",
                        b.binding
                    ))
                    .unwrap();
                    prog.text = pattern
                        .replace(&prog.text, format!("${{1}}{name}"))
                        .into_owned();
                }
            }
        }
        prog.bindings = shaders::parse(&prog.text).0;
        let prog = Arc::new(prog);
        self.compute_variants.insert(variant_key, prog.clone());
        self.dispatch_program(prog, p, r, d, q, e)
    }
    #[allow(clippy::too_many_arguments)] // Immediate-context protocol arguments.
    fn dispatch_program(
        &mut self,
        prog: Arc<Program>,
        p: &[u32],
        r: &mut Resources,
        d: &Device,
        q: &Queue,
        e: &mut Option<CommandEncoder>,
    ) -> Result<()> {
        let prog = self.specialize_sampling(prog, 2, r, d);
        let key = prog.label.clone()
            + &prog.text.len().to_string()
            + &format!("{:p}", Arc::as_ptr(&prog));
        if !self.compute.contains_key(&key) {
            let entries = prog
                .bindings
                .iter()
                .filter(|b| b.group == 0)
                .map(|b| entry(b, 2))
                .collect::<Vec<_>>();
            let bgl = d.create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: Some(&prog.label),
                entries: &entries,
            });
            let layout = d.create_pipeline_layout(&PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
            let module = d.create_shader_module(ShaderModuleDescriptor {
                label: Some(&prog.label),
                source: ShaderSource::Wgsl(prog.text.clone().into()),
            });
            let pipeline = d.create_compute_pipeline(&ComputePipelineDescriptor {
                label: Some(&prog.label),
                layout: Some(&layout),
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });
            self.compute
                .insert(key.clone(), (pipeline, bgl, prog.clone()));
        }
        let (pl, bgl, prog) = self.compute[&key].clone();
        let Some(bg) = self.group(2, 0, &prog, &bgl, r, d, q, e) else {
            self.skipped += 1;
            return Ok(());
        };
        let enc =
            e.get_or_insert_with(|| d.create_command_encoder(&CommandEncoderDescriptor::default()));
        let mut pass = enc.begin_compute_pass(&ComputePassDescriptor::default());
        pass.set_pipeline(&pl);
        pass.set_bind_group(0, &bg.0, &bg.1);
        pass.dispatch_workgroups(p[0], p[1], p[2]);
        drop(pass);
        for id in self.state.uav[2] {
            if let Some(view) = r.views.get(&id)
                && !view.is_buf
                && let Some(t) = r.textures.get_mut(&view.res)
            {
                t.generation += 1;
            }
        }
        self.dispatches += 1;
        Ok(())
    }
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    #[test]
    fn gather_component_expressions_do_not_hide_the_texture_sampler_pair() {
        for component in ["0i", "i32(0u)", "select(0i, 1i, true)", "component"] {
            let text = format!(
                "const component = 0i; @group(0) @binding(22) var s6: sampler; @group(0) @binding(38) var t6: texture_2d<f32>; @compute @workgroup_size(1) fn main() {{ _ = textureGather({component}, t6, s6, vec2f(0.5)); }}"
            );
            let module = naga::front::wgsl::parse_str(&text).unwrap();
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
            let program = Program {
                bindings: shaders::parse(&text).0,
                text,
                label: "gather component expression".into(),
                outputs: vec![],
                pack: None,
                consts: None,
                vid: false,
                iid: false,
            };
            let variant = point_sampling_variant(&program, &[38]);
            assert_eq!(
                variant.bindings[0].kind, "sampler-nonfiltering",
                "component: {component}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn float32_gather_with_component_and_depth_gather_compare_validate_on_metal() {
        let text = "@group(0) @binding(22) var s6: sampler; @group(0) @binding(23) var c7: sampler_comparison; @group(0) @binding(38) var t6: texture_2d<f32>; @group(0) @binding(39) var t7: texture_depth_2d; @compute @workgroup_size(1) fn main() { _ = textureGather(0i, t6, s6, vec2f(0.5)); _ = textureGatherCompare(t7, c7, vec2f(0.5), 0.5); }";
        let original = Program {
            text: text.into(),
            label: "float32 gather regression".into(),
            bindings: shaders::parse(text).0,
            outputs: vec![],
            pack: None,
            consts: None,
            vid: false,
            iid: false,
        };
        let program = point_sampling_variant(&original, &[38]);
        let instance = Instance::new(InstanceDescriptor {
            backends: Backends::METAL,
            ..InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, _) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let entries = program
            .bindings
            .iter()
            .map(|binding| entry(binding, 2))
            .collect::<Vec<_>>();
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &entries,
        });
        let module = device.create_shader_module(ShaderModuleDescriptor {
            label: None,
            source: ShaderSource::Wgsl(program.text.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let _pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
            label: None,
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let texture = |format| {
            device
                .create_texture(&TextureDescriptor {
                    label: None,
                    size: Extent3d {
                        width: 2,
                        height: 2,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let float = texture(TextureFormat::R32Float);
        let depth = texture(TextureFormat::Depth32Float);
        let nearest = device.create_sampler(&Default::default());
        let comparison = device.create_sampler(&SamplerDescriptor {
            compare: Some(CompareFunction::LessEqual),
            ..Default::default()
        });
        let _bindings = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[
                BindGroupEntry {
                    binding: 22,
                    resource: BindingResource::Sampler(&nearest),
                },
                BindGroupEntry {
                    binding: 23,
                    resource: BindingResource::Sampler(&comparison),
                },
                BindGroupEntry {
                    binding: 38,
                    resource: BindingResource::TextureView(&float),
                },
                BindGroupEntry {
                    binding: 39,
                    resource: BindingResource::TextureView(&depth),
                },
            ],
        });
        let error = pollster::block_on(scope.pop());
        assert!(error.is_none(), "float32 gather pipeline failed: {error:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn float32_sampling_retains_linear_filtering_for_unrelated_color_texture() {
        let text = "@group(0) @binding(16) var depthSampler: sampler; @group(0) @binding(17) var colorSampler: sampler; @group(0) @binding(32) var depth: texture_2d<f32>; @group(0) @binding(33) var color: texture_2d<f32>; @group(0) @binding(34) var loadOnly: texture_2d<f32>; @compute @workgroup_size(1) fn main() { _ = textureSampleLevel(depth, depthSampler, vec2f(0.5), 0.0); _ = textureSampleLevel(color, colorSampler, vec2f(0.5), 0.0); _ = textureLoad(loadOnly, vec2i(0), 0); }";
        let original = Program {
            text: text.into(),
            label: "sampling regression".into(),
            bindings: shaders::parse(text).0,
            outputs: vec![],
            pack: None,
            consts: None,
            vid: false,
            iid: false,
        };
        let program = point_sampling_variant(&original, &[32, 34]);
        let instance = Instance::new(InstanceDescriptor {
            backends: Backends::METAL,
            ..InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let entries = program
            .bindings
            .iter()
            .map(|binding| entry(binding, 2))
            .collect::<Vec<_>>();
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &entries,
        });
        let module = device.create_shader_module(ShaderModuleDescriptor {
            label: None,
            source: ShaderSource::Wgsl(program.text.clone().into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let _pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
            label: None,
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let texture = |format| {
            device
                .create_texture(&TextureDescriptor {
                    label: None,
                    size: Extent3d {
                        width: 2,
                        height: 2,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let depth = texture(TextureFormat::R32Float);
        let color = texture(TextureFormat::Rgba8Unorm);
        let load_only = texture(TextureFormat::Rgba32Float);
        let mut config = wasmtime::Config::new();
        config.wasm_threads(true).shared_memory(true);
        let engine = wasmtime::Engine::new(&config).unwrap();
        let memory = Memory(
            wasmtime::SharedMemory::new(&engine, wasmtime::MemoryType::shared(1, 1)).unwrap(),
        );
        let mut resources = Resources::new(&device, &queue, false);
        let words = [0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0, 0, 0, 32.0f32.to_bits()];
        let mut command = vec![7, 3];
        command.extend(words);
        resources
            .execute(16, &command, &memory, &device, &queue, &mut None)
            .unwrap();
        let nearest = resources.states[&7].nonfiltering_sampler.clone().unwrap();
        let linear = resources.states[&7].sampler.clone().unwrap();
        for (id, dxgi) in [(1, 41), (3, 2)] {
            resources
                .execute(
                    3,
                    &[id, 2, 2, 2, 1, 1, 1, dxgi, formats::BIND_SRV, 1],
                    &memory,
                    &device,
                    &queue,
                    &mut None,
                )
                .unwrap();
            resources
                .execute(
                    17,
                    &[id + 1, 0, id, dxgi, 4, 0, 1, 0, 1],
                    &memory,
                    &device,
                    &queue,
                    &mut None,
                )
                .unwrap();
        }
        let run_config = serde_json::from_value(serde_json::json!({ "build_dir": "/unused", "cache_dir": "/unused", "support_dir": "/unused", "data": {} })).unwrap();
        let mut draws = DrawEngine::new(&device, &queue, &run_config).unwrap();
        draws.state.srv[2][0] = 2;
        draws.state.srv[2][2] = 4;
        draws.state.smp[2][0] = 7;
        let source = Arc::new(original);
        let specialized = draws.specialize_sampling(source.clone(), 2, &resources, &device);
        assert!(Arc::ptr_eq(
            &specialized,
            &draws.specialize_sampling(source, 2, &resources, &device)
        ));
        assert_eq!(specialized.label, program.label);
        assert_eq!(specialized.bindings[0].kind, "sampler-nonfiltering");
        assert_eq!(specialized.bindings[1].kind, "sampler");
        command[2] = 0;
        resources
            .execute(16, &command, &memory, &device, &queue, &mut None)
            .unwrap();
        assert_eq!(
            resources.states[&7].nonfiltering_sampler,
            resources.states[&7].sampler
        );
        let _bindings = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[
                BindGroupEntry {
                    binding: 16,
                    resource: BindingResource::Sampler(&nearest),
                },
                BindGroupEntry {
                    binding: 17,
                    resource: BindingResource::Sampler(&linear),
                },
                BindGroupEntry {
                    binding: 32,
                    resource: BindingResource::TextureView(&depth),
                },
                BindGroupEntry {
                    binding: 33,
                    resource: BindingResource::TextureView(&color),
                },
                BindGroupEntry {
                    binding: 34,
                    resource: BindingResource::TextureView(&load_only),
                },
            ],
        });
        let error = pollster::block_on(scope.pop());
        assert!(error.is_none(), "float32 sampling layout failed: {error:?}");
    }

    #[test]
    fn unsupported_base_vertex_is_folded_even_without_vertex_id() {
        assert!(fold_base_vertex(false, false));
        assert!(!fold_base_vertex(false, true));
        assert!(fold_base_vertex(true, true));
    }

    #[test]
    fn unsupported_negative_base_vertex_rejects_an_unrepresentable_binding_offset() {
        // base=-2 with indices [2,3,4] requires vertices [0,1,2]. Clamping a -32-byte
        // binding offset to zero would instead fetch vertices [2,3,4].
        assert!(folded_binding_offset(0, -32, false).is_err());
        assert_eq!(folded_binding_offset(48, -32, false).unwrap(), 16);
        assert_eq!(folded_binding_offset(0, 32, false).unwrap(), 32);
        // Keep the pre-existing vertex-ID folding policy on devices with native base-vertex support.
        assert_eq!(folded_binding_offset(0, -32, true).unwrap(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn indirect_fallback_reads_pending_gpu_writes_and_preserves_draw_arguments() {
        let instance = Instance::new(InstanceDescriptor {
            backends: Backends::METAL,
            ..InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let mut staging = None;
        for (kind, words, expected) in [
            (
                4,
                vec![12u32, 3, 5, (-2i32) as u32, 9],
                vec![3, 12, 3, 5, (-2i32) as u32, 9],
            ),
            (5, vec![6u32, 4, 2, 3], vec![2, 6, 4, 2, 0, 3]),
        ] {
            let scope = device.push_error_scope(ErrorFilter::Validation);
            let arguments = device.create_buffer(&BufferDescriptor {
                label: Some("GPU generated arguments without hardware indirect usage"),
                size: 32,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let writes = words
                .iter()
                .enumerate()
                .map(|(i, word)| format!("args[{}] = {word}u;", i + 1))
                .collect::<String>();
            let module = device.create_shader_module(ShaderModuleDescriptor {
                label: None,
                source: ShaderSource::Wgsl(format!("@group(0) @binding(0) var<storage, read_write> args: array<u32>; @compute @workgroup_size(1) fn main() {{ {writes} }}").into()),
            });
            let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
                label: None,
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });
            let bindings = device.create_bind_group(&BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[BindGroupEntry {
                    binding: 0,
                    resource: arguments.as_entire_binding(),
                }],
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &bindings, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            let packet = resolve_indirect_draw(
                &[kind, 123, 4, 0, 0, 0],
                &arguments,
                &device,
                &queue,
                &mut Some(encoder),
                &mut staging,
            )
            .unwrap();
            assert_eq!(packet, expected);
            assert_eq!(staging.as_ref().unwrap().size(), 20);
            assert!(pollster::block_on(scope.pop()).is_none());
        }
    }
}
