//! Offscreen back buffers survive surface loss; screenshots always read that target.
pub use super::resources::flush;
use super::{Resources, SURFACE_CONTROL, SURFACE_VERSION, SurfaceRequest};
use anyhow::{Result, ensure};
use std::{path::Path, sync::atomic::Ordering};
use wgpu::*;
pub fn encoder<'a>(device: &Device, e: &'a mut Option<CommandEncoder>) -> &'a mut CommandEncoder {
    e.get_or_insert_with(|| {
        device.create_command_encoder(&CommandEncoderDescriptor {
            label: Some("game commands"),
        })
    })
}
fn target_view(t: &super::resources::Texture, mip: u32, slice: u32) -> TextureView {
    t.tex.create_view(&TextureViewDescriptor {
        dimension: Some(if t.dimension == TextureDimension::D3 {
            TextureViewDimension::D3
        } else {
            TextureViewDimension::D2
        }),
        base_mip_level: mip,
        mip_level_count: Some(1),
        base_array_layer: if t.dimension == TextureDimension::D3 {
            0
        } else {
            slice
        },
        array_layer_count: if t.dimension == TextureDimension::D3 {
            None
        } else {
            Some(1)
        },
        ..Default::default()
    })
}
pub fn clear_rt(
    r: &Resources,
    d: &Device,
    e: &mut Option<CommandEncoder>,
    p: &[u32],
) -> Result<()> {
    ensure!(p.len() >= 7, "short CLEAR_RT");
    if let Some(t) = r.textures.get(&p[0]) {
        let view = target_view(t, p[1], p[2]);
        let c = Color {
            r: f32::from_bits(p[3]) as f64,
            g: f32::from_bits(p[4]) as f64,
            b: f32::from_bits(p[5]) as f64,
            a: f32::from_bits(p[6]) as f64,
        };
        encoder(d, e).begin_render_pass(&RenderPassDescriptor {
            label: Some("clear RT"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: if t.dimension == TextureDimension::D3 {
                    Some(p[2])
                } else {
                    None
                },
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(c),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    Ok(())
}
pub fn clear_ds(
    r: &Resources,
    d: &Device,
    e: &mut Option<CommandEncoder>,
    p: &[u32],
) -> Result<()> {
    ensure!(p.len() >= 6, "short CLEAR_DS");
    if let Some(t) = r.textures.get(&p[0]) {
        let view = target_view(t, p[1], p[2]);
        let stencil = matches!(
            t.format,
            TextureFormat::Depth24PlusStencil8
                | TextureFormat::Depth32FloatStencil8
                | TextureFormat::Stencil8
        );
        encoder(d, e).begin_render_pass(&RenderPassDescriptor {
            label: Some("clear DS"),
            color_attachments: &[],
            depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                view: &view,
                depth_ops: Some(Operations {
                    load: if p[3] & 1 != 0 {
                        LoadOp::Clear(f32::from_bits(p[4]))
                    } else {
                        LoadOp::Load
                    },
                    store: StoreOp::Store,
                }),
                stencil_ops: stencil.then_some(Operations {
                    load: if p[3] & 2 != 0 {
                        LoadOp::Clear(p[5])
                    } else {
                        LoadOp::Load
                    },
                    store: StoreOp::Store,
                }),
            }),
            ..Default::default()
        });
    }
    Ok(())
}
pub struct Presentation {
    instance: Instance,
    adapter: Adapter,
    device: Device,
    surface: Option<Surface<'static>>,
    request: Option<SurfaceRequest>,
    version: u64,
    config: Option<SurfaceConfiguration>,
    blit: Option<RenderPipeline>,
    sampler: Option<Sampler>,
}
impl Presentation {
    pub fn new(instance: Instance, adapter: Adapter, device: Device) -> Self {
        Self {
            instance,
            adapter,
            device,
            surface: None,
            request: None,
            version: u64::MAX,
            config: None,
            blit: None,
            sampler: None,
        }
    }
    pub fn synchronize(&mut self) -> Result<()> {
        if SURFACE_VERSION.load(Ordering::Acquire) == self.version {
            return Ok(());
        }
        let (version, request, window_surface) = {
            let state = SURFACE_CONTROL.state.lock().unwrap();
            #[cfg(feature = "window")]
            let window_surface = if matches!(state.request, Some(SurfaceRequest::Window(_))) {
                super::WINDOW_SURFACE.lock().unwrap().take()
            } else {
                None
            };
            #[cfg(not(feature = "window"))]
            let window_surface: Option<Surface<'static>> = None;
            (state.version, state.request.clone(), window_surface)
        };
        // Finish submitted blits/presents before destroying their surface. No
        // surface frame survives present(), and this thread is the only presenter.
        if self.surface.is_some() {
            self.device.poll(PollType::wait_indefinitely())?;
        }
        self.surface = None;
        self.config = None;
        self.blit = None;
        self.request = request;
        self.surface = match &self.request {
            // made on the window's own thread by set_window
            #[cfg(feature = "window")]
            Some(SurfaceRequest::Window(_)) => window_surface,
            Some(SurfaceRequest::Native { handle, .. }) => {
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                {
                    Some(unsafe {
                        self.instance.create_surface_unsafe(
                            SurfaceTargetUnsafe::CoreAnimationLayer(
                                *handle as *mut std::ffi::c_void,
                            ),
                        )
                    }?)
                }
                #[cfg(target_os = "android")]
                {
                    use wgpu::rwh::{
                        AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle,
                        RawWindowHandle,
                    };
                    let wh = AndroidNdkWindowHandle::new(
                        std::ptr::NonNull::new(*handle as *mut std::ffi::c_void).unwrap(),
                    );
                    Some(unsafe {
                        self.instance
                            .create_surface_unsafe(SurfaceTargetUnsafe::RawHandle {
                                raw_window_handle: RawWindowHandle::AndroidNdk(wh),
                                raw_display_handle: Some(RawDisplayHandle::Android(
                                    AndroidDisplayHandle::new(),
                                )),
                            })
                    }?)
                }
                #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
                {
                    let _ = handle;
                    None
                }
            }
            None => None,
        };
        #[cfg(not(feature = "window"))]
        let _ = window_surface;
        self.version = version;
        // A newer request may have arrived during polling/creation; only this
        // snapshot is acknowledged, leaving its detach caller waiting safely.
        SURFACE_CONTROL.acknowledge(version);
        Ok(())
    }
    pub fn present(
        &mut self,
        id: u32,
        r: &Resources,
        d: &Device,
        q: &Queue,
        e: &mut Option<CommandEncoder>,
    ) -> Result<bool> {
        self.synchronize()?;
        let Some(surface) = &self.surface else {
            return Ok(false);
        };
        let Some(t) = r.textures.get(&id) else {
            return Ok(false);
        };
        let (w, h) = match &self.request {
            #[cfg(feature = "window")]
            Some(SurfaceRequest::Window(window)) => {
                let s = window.inner_size();
                (s.width, s.height)
            }
            Some(SurfaceRequest::Native { width, height, .. }) => (*width, *height),
            None => (t.width, t.height),
        };
        if w == 0 || h == 0 {
            return Ok(false);
        }
        if self
            .config
            .as_ref()
            .is_none_or(|c| c.width != w || c.height != h)
        {
            flush(q, e);
            let caps = surface.get_capabilities(&self.adapter);
            // Use a linear surface format. The game's final pass has already applied its colour transform.
            let format = caps
                .formats
                .iter()
                .copied()
                .find(|f| !f.is_srgb())
                .unwrap_or(caps.formats[0]);
            let config = SurfaceConfiguration {
                usage: TextureUsages::RENDER_ATTACHMENT,
                format,
                width: w,
                height: h,
                present_mode: PresentMode::Fifo,
                desired_maximum_frame_latency: 2,
                alpha_mode: caps.alpha_modes[0],
                view_formats: vec![],
                color_space: Default::default(),
            };
            surface.configure(d, &config);
            self.config = Some(config);
        }
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(false);
            }
            _ => {
                surface.configure(d, self.config.as_ref().unwrap());
                return Ok(false);
            }
        };
        let format = self.config.as_ref().unwrap().format;
        let pipeline=self.blit.get_or_insert_with(||{
            let module=d.create_shader_module(ShaderModuleDescriptor{label:Some("present blit"),source:ShaderSource::Wgsl("@group(0) @binding(0) var src: texture_2d<f32>;\n@group(0) @binding(1) var smp: sampler;\nstruct Out { @builtin(position) pos: vec4f, @location(0) uv:vec2f };\n@vertex fn vs(@builtin(vertex_index) i:u32)->Out {var p=array<vec2f,3>(vec2f(-1,-1),vec2f(3,-1),vec2f(-1,3));var o:Out;o.pos=vec4f(p[i],0,1);o.uv=p[i]*vec2f(0.5,-0.5)+vec2f(0.5);return o;}\n@fragment fn fs(i:Out)->@location(0) vec4f {return textureSampleLevel(src,smp,i.uv,0);}".into())});
            d.create_render_pipeline(&RenderPipelineDescriptor{label:Some("present"),layout:None,vertex:VertexState{module:&module,entry_point:Some("vs"),compilation_options:Default::default(),buffers:&[]},fragment:Some(FragmentState{module:&module,entry_point:Some("fs"),compilation_options:Default::default(),targets:&[Some(ColorTargetState{format,blend:None,write_mask:ColorWrites::ALL})]}),primitive:Default::default(),depth_stencil:None,multisample:Default::default(),multiview_mask:None,cache:None})
        });
        let sampler = self.sampler.get_or_insert_with(|| {
            d.create_sampler(&SamplerDescriptor {
                label: Some("present sampler"),
                ..Default::default()
            })
        });
        let src = t.tex.create_view(&TextureViewDescriptor {
            dimension: Some(TextureViewDimension::D2),
            base_mip_level: 0,
            mip_level_count: Some(1),
            base_array_layer: 0,
            array_layer_count: Some(1),
            ..Default::default()
        });
        let bg = d.create_bind_group(&BindGroupDescriptor {
            label: Some("present"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(&src),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(sampler),
                },
            ],
        });
        let dst = frame.texture.create_view(&Default::default());
        {
            let mut pass = encoder(d, e).begin_render_pass(&RenderPassDescriptor {
                label: Some("present"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &dst,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::BLACK),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        flush(q, e);
        q.present(frame);
        Ok(true)
    }
}
impl Drop for Presentation {
    fn drop(&mut self) {
        if self.surface.is_some() {
            // Also cover errors that exit run() before its normal queue drain.
            let _ = self.device.poll(PollType::wait_indefinitely());
            self.surface = None;
        }
    }
}
pub fn screenshot(
    id: u32,
    path: &Path,
    r: &Resources,
    d: &Device,
    q: &Queue,
    e: &mut Option<CommandEncoder>,
) -> Result<()> {
    let Some(t) = r.textures.get(&id) else {
        crate::emit(&format!("[gpu] screenshot: unknown texture {id}"));
        return Ok(());
    };
    ensure!(t.samples == 1, "multisampled screenshot");
    let bpp = match t.format {
        TextureFormat::Rgba16Float => 8,
        TextureFormat::R8Unorm => 1,
        TextureFormat::Rg8Unorm => 2,
        _ => 4,
    };
    let bpr = (t.width * bpp).div_ceil(256) * 256;
    let size = bpr as u64 * t.height as u64;
    flush(q, e);
    let rb = d.create_buffer(&BufferDescriptor {
        label: Some("screenshot readback"),
        size,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let enc = encoder(d, e);
    enc.copy_texture_to_buffer(
        TexelCopyTextureInfo {
            texture: &t.tex,
            mip_level: 0,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        },
        TexelCopyBufferInfo {
            buffer: &rb,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: Some(t.height),
            },
        },
        Extent3d {
            width: t.width,
            height: t.height,
            depth_or_array_layers: 1,
        },
    );
    flush(q, e);
    let (tx, rx) = std::sync::mpsc::channel();
    rb.slice(..).map_async(MapMode::Read, move |v| {
        let _ = tx.send(v);
    });
    d.poll(PollType::wait_indefinitely())?;
    rx.recv()??;
    let mut out = vec![0; t.width as usize * t.height as usize * 4];
    let mut non_black = 0;
    {
        let data = rb.slice(..).get_mapped_range()?;
        for y in 0..t.height as usize {
            for x in 0..t.width as usize {
                let o = y * bpr as usize + x * bpp as usize;
                let px = texel(t.format, &data[o..o + bpp as usize]);
                if px[0] | px[1] | px[2] != 0 {
                    non_black += 1;
                }
                out[(y * t.width as usize + x) * 4..(y * t.width as usize + x + 1) * 4]
                    .copy_from_slice(&px);
            }
        }
    }
    rb.unmap();
    rb.destroy();
    let mut png = png::Encoder::new(
        std::io::BufWriter::new(std::fs::File::create(path)?),
        t.width,
        t.height,
    );
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header()?.write_image_data(&out)?;
    crate::emit(&format!(
        "[gpu] screenshot {} {}x{} {:?}, non-black {non_black}",
        path.display(),
        t.width,
        t.height,
        t.format
    ));
    Ok(())
}
fn half(h: u16) -> f32 {
    let s = if h & 0x8000 != 0 { -1. } else { 1. };
    let e = (h >> 10) & 31;
    let m = h & 1023;
    if e == 0 {
        s * m as f32 * 2f32.powi(-24)
    } else if e == 31 {
        if m == 0 { s * f32::INFINITY } else { f32::NAN }
    } else {
        s * 2f32.powi(e as i32 - 15) * (1. + m as f32 / 1024.)
    }
}
fn clamp(v: f32) -> u8 {
    (v.max(0.) * 255.).round().clamp(0., 255.) as u8
}
fn texel(f: TextureFormat, b: &[u8]) -> [u8; 4] {
    match f {
        TextureFormat::Bgra8Unorm | TextureFormat::Bgra8UnormSrgb => [b[2], b[1], b[0], b[3]],
        TextureFormat::Rgba16Float => {
            std::array::from_fn(|i| clamp(half(u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]))))
        }
        TextureFormat::Rg16Float => [
            clamp(half(u16::from_le_bytes([b[0], b[1]]))),
            clamp(half(u16::from_le_bytes([b[2], b[3]]))),
            0,
            255,
        ],
        TextureFormat::R32Float => {
            let v = clamp(f32::from_le_bytes(b.try_into().unwrap()));
            [v, v, v, 255]
        }
        TextureFormat::R8Unorm => [b[0], b[0], b[0], 255],
        TextureFormat::Rg8Unorm => [b[0], b[1], 0, 255],
        TextureFormat::Rgb10a2Unorm => {
            let v = u32::from_le_bytes(b.try_into().unwrap());
            [
                ((v & 1023) as f32 / 1023. * 255.) as u8,
                (((v >> 10) & 1023) as f32 / 1023. * 255.) as u8,
                (((v >> 20) & 1023) as f32 / 1023. * 255.) as u8,
                255,
            ]
        }
        _ => [b[0], b[1], b[2], b[3]],
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn screenshot_colours() {
        assert_eq!(
            texel(TextureFormat::Bgra8Unorm, &[3, 2, 1, 255]),
            [1, 2, 3, 255]
        );
        assert_eq!(half(0x3c00), 1.);
        assert_eq!(half(0xbc00), -1.);
        assert_eq!(clamp(f32::NAN), 0);
    }
}
