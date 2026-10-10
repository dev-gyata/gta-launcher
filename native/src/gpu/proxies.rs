//! D3D allows depth textures in ordinary float slots and SampleCmp on floats.
//! WebGPU types those bindings differently; refresh a typed proxy after writes.
// The per-draw caches are keyed by small integer lists: a fast non-cryptographic hash (SipHash was ~9 % of the thread).
use super::{
    formats,
    resources::{Resources, encoder},
    shaders::Binding,
};
use rustc_hash::FxHashMap as HashMap;
use wgpu::*;
#[derive(Default)]
pub struct Proxies {
    views: HashMap<(u32, TextureViewDimension, TextureFormat), TextureView>,
    copies: HashMap<(u32, u8), Proxy>,
    pipelines: HashMap<u8, RenderPipeline>,
}
struct Proxy {
    tex: Texture,
    generation: u64,
    initialized: bool,
}
impl Proxies {
    pub fn new() -> Self {
        Self::default()
    }
    /// `open_pass`: the draw engine's open render pass, ended (set to None) before a proxy is refreshed with a pass
    /// of its own on the same encoder.
    pub fn view<P>(
        &mut self,
        id: u32,
        b: &Binding,
        r: &Resources,
        d: &Device,
        e: &mut Option<CommandEncoder>,
        open_pass: &mut Option<P>,
    ) -> Option<TextureView> {
        let srv = r.views.get(&id)?;
        if b.kind == "storage-texture" {
            return srv.view.clone();
        }
        let source = r.textures.get(&srv.res)?;
        let kind = if formats::is_depth(source.format) && b.sample != TextureSampleType::Depth {
            Some(if b.sample == TextureSampleType::Uint {
                1
            } else {
                0
            })
        } else if !formats::is_depth(source.format) && b.sample == TextureSampleType::Depth {
            Some(2)
        } else {
            None
        };
        let format = match kind {
            Some(0) => TextureFormat::R32Float,
            Some(1) => TextureFormat::R8Uint,
            Some(2) => TextureFormat::Depth32Float,
            _ => srv.format,
        };
        let tex = if let Some(kind) = kind {
            if !self.copies.contains_key(&(srv.res, kind)) {
                let tex = d.create_texture(&TextureDescriptor {
                    label: Some("D3D typed sampling proxy"),
                    size: Extent3d {
                        width: source.width,
                        height: source.height,
                        depth_or_array_layers: source.depth,
                    },
                    mip_level_count: source.mips,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                });
                self.copies.insert(
                    (srv.res, kind),
                    Proxy {
                        tex,
                        generation: 0,
                        initialized: false,
                    },
                );
            }
            let proxy = self.copies.get_mut(&(srv.res, kind)).unwrap();
            if !proxy.initialized || proxy.generation != source.generation {
                let pipeline = self
                    .pipelines
                    .entry(kind)
                    .or_insert_with(|| pipeline(d, kind));
                for mip in 0..source.mips {
                    for layer in 0..source.depth {
                        let src = source.tex.create_view(&TextureViewDescriptor {
                            dimension: Some(TextureViewDimension::D2),
                            base_mip_level: mip,
                            mip_level_count: Some(1),
                            base_array_layer: layer,
                            array_layer_count: Some(1),
                            aspect: if kind == 0 {
                                TextureAspect::DepthOnly
                            } else if kind == 1 {
                                TextureAspect::StencilOnly
                            } else {
                                TextureAspect::All
                            },
                            ..Default::default()
                        });
                        let dst = proxy.tex.create_view(&TextureViewDescriptor {
                            dimension: Some(TextureViewDimension::D2),
                            base_mip_level: mip,
                            mip_level_count: Some(1),
                            base_array_layer: layer,
                            array_layer_count: Some(1),
                            ..Default::default()
                        });
                        let bg = d.create_bind_group(&BindGroupDescriptor {
                            label: Some("proxy source"),
                            layout: &pipeline.get_bind_group_layout(0),
                            entries: &[BindGroupEntry {
                                binding: 0,
                                resource: BindingResource::TextureView(&src),
                            }],
                        });
                        let colors = if kind == 2 {
                            vec![]
                        } else {
                            vec![Some(RenderPassColorAttachment {
                                view: &dst,
                                depth_slice: None,
                                resolve_target: None,
                                ops: Operations {
                                    load: LoadOp::Clear(Color::TRANSPARENT),
                                    store: StoreOp::Store,
                                },
                            })]
                        };
                        *open_pass = None;
                        let mut pass = encoder(d, e).begin_render_pass(&RenderPassDescriptor {
                            label: Some("refresh sampling proxy"),
                            color_attachments: &colors,
                            depth_stencil_attachment: if kind == 2 {
                                Some(RenderPassDepthStencilAttachment {
                                    view: &dst,
                                    depth_ops: Some(Operations {
                                        load: LoadOp::Clear(1.),
                                        store: StoreOp::Store,
                                    }),
                                    stencil_ops: None,
                                })
                            } else {
                                None
                            },
                            ..Default::default()
                        });
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, &bg, &[]);
                        pass.draw(0..3, 0..1);
                    }
                }
                proxy.generation = source.generation;
                proxy.initialized = true;
            }
            proxy.tex.clone()
        } else {
            source.tex.clone()
        };
        let key = (id, b.dim, format);
        if let Some(view) = self.views.get(&key) {
            return Some(view.clone());
        }
        let mip = srv.desc[5].min(source.mips - 1);
        let mips = if srv.desc[6] == 0 || srv.desc[6] == u32::MAX {
            source.mips - mip
        } else {
            srv.desc[6].min(source.mips - mip)
        };
        let first = srv.desc[7].min(source.depth - 1);
        let layers = match b.dim {
            TextureViewDimension::D2 | TextureViewDimension::D1 => Some(1),
            TextureViewDimension::Cube => Some(6),
            TextureViewDimension::D2Array | TextureViewDimension::CubeArray => {
                Some(if srv.desc[8] == 0 {
                    source.depth - first
                } else {
                    srv.desc[8].min(source.depth - first)
                })
            }
            TextureViewDimension::D3 => None,
        };
        if layers.is_some_and(|n| n > source.depth - first) {
            return None;
        }
        let view = tex.create_view(&TextureViewDescriptor {
            format: Some(format),
            dimension: Some(b.dim),
            base_mip_level: mip,
            mip_level_count: Some(mips),
            base_array_layer: if b.dim == TextureViewDimension::D3 {
                0
            } else {
                first
            },
            array_layer_count: layers,
            aspect: if kind.is_none() && formats::is_depth(source.format) {
                if matches!(srv.desc[3], 22 | 47) {
                    TextureAspect::StencilOnly
                } else {
                    TextureAspect::DepthOnly
                }
            } else {
                TextureAspect::All
            },
            ..Default::default()
        });
        self.views.insert(key, view.clone());
        Some(view)
    }
    /// IDs are never reused, but stale cache references would keep streamed textures alive.
    pub fn remove(&mut self, id: u32) {
        self.views.retain(|(view, ..), _| *view != id);
        self.copies.retain(|(res, ..), _| *res != id);
    }
}
fn pipeline(d: &Device, kind: u8) -> RenderPipeline {
    let prefix = "@vertex fn vs(@builtin(vertex_index) i:u32)->@builtin(position) vec4f{var p=array<vec2f,3>(vec2f(-1,-1),vec2f(3,-1),vec2f(-1,3));return vec4f(p[i],0,1);}";
    let code = match kind {
        0 => format!(
            "@group(0) @binding(0) var src:texture_depth_2d;{prefix}@fragment fn fs(@builtin(position) p:vec4f)->@location(0) vec4f{{return vec4f(textureLoad(src,vec2i(p.xy),0),0,0,1);}}"
        ),
        1 => format!(
            "@group(0) @binding(0) var src:texture_2d<u32>;{prefix}@fragment fn fs(@builtin(position) p:vec4f)->@location(0) vec4u{{return textureLoad(src,vec2i(p.xy),0);}}"
        ),
        _ => format!(
            "@group(0) @binding(0) var src:texture_2d<f32>;{prefix}@fragment fn fs(@builtin(position) p:vec4f)->@builtin(frag_depth) f32{{return textureLoad(src,vec2i(p.xy),0).x;}}"
        ),
    };
    let m = d.create_shader_module(ShaderModuleDescriptor {
        label: Some("D3D sampling conversion"),
        source: ShaderSource::Wgsl(code.into()),
    });
    let colors = if kind == 2 {
        vec![]
    } else {
        vec![Some(ColorTargetState {
            format: if kind == 0 {
                TextureFormat::R32Float
            } else {
                TextureFormat::R8Uint
            },
            blend: None,
            write_mask: ColorWrites::ALL,
        })]
    };
    d.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some("sampling proxy"),
        layout: None,
        vertex: VertexState {
            module: &m,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(FragmentState {
            module: &m,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &colors,
        }),
        primitive: Default::default(),
        depth_stencil: if kind == 2 {
            Some(DepthStencilState {
                format: TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            })
        } else {
            None
        },
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}
