//! D3D11 immediate-context state. Field positions follow the worker's S object.
#[derive(Clone)]
pub struct DrawState {
    pub shader: [u32; 3],
    pub layout: u32,
    pub topo: u32,
    pub vb: [[u32; 3]; 16],
    pub ib: [u32; 3],
    pub cb: [[[u32; 3]; 16]; 3],
    pub srv: [[u32; 128]; 3],
    pub smp: [[u32; 16]; 3],
    pub uav: [[u32; 8]; 3],
    pub rt: [[u32; 4]; 8],
    pub ds: [u32; 5],
    pub blend: u32,
    pub factor: [f32; 4],
    pub mask: u32,
    pub depth: u32,
    pub stencil_ref: u32,
    pub raster: u32,
    pub viewport: Option<[f32; 6]>,
    pub scissor: Option<[u32; 4]>,
}
impl DrawState {
    pub fn execute(&mut self, op: u32, p: &[u32]) -> bool {
        match op {
            18 => self.shader[p[0] as usize] = p[1],
            19 => self.layout = p[0],
            20 => self.topo = p[0],
            21 => {
                for i in 0..p[1] as usize {
                    if p[0] as usize + i < 16 {
                        self.vb[p[0] as usize + i].copy_from_slice(&p[2 + i * 3..5 + i * 3]);
                    }
                }
            }
            22 => self.ib.copy_from_slice(&p[..3]),
            23 => {
                for i in 0..p[2] as usize {
                    if p[1] as usize + i < 16 {
                        self.cb[p[0] as usize][p[1] as usize + i]
                            .copy_from_slice(&p[3 + i * 3..6 + i * 3]);
                    }
                }
            }
            24 | 25 | 38 => {
                for i in 0..p[2] as usize {
                    let slot = p[1] as usize + i;
                    let stage = p[0] as usize;
                    match op {
                        24 if slot < 128 => self.srv[stage][slot] = p[3 + i],
                        25 if slot < 16 => self.smp[stage][slot] = p[3 + i],
                        38 if slot < 8 => self.uav[stage][slot] = p[3 + i],
                        _ => {}
                    }
                }
            }
            26 => {
                for i in 0..8 {
                    self.rt[i].copy_from_slice(&p[i * 4..i * 4 + 4]);
                }
                self.ds.copy_from_slice(&p[32..37]);
            }
            27 => {
                self.blend = p[0];
                for i in 0..4 {
                    self.factor[i] = f32::from_bits(p[i + 1]);
                }
                self.mask = p[5];
            }
            28 => {
                self.depth = p[0];
                self.stencil_ref = p[1];
            }
            29 => self.raster = p[0],
            30 => {
                self.viewport = if p[0] > 0 {
                    Some(std::array::from_fn(|i| f32::from_bits(p[i + 1])))
                } else {
                    None
                };
            }
            31 => {
                self.scissor = if p[0] > 0 {
                    Some(p[1..5].try_into().unwrap())
                } else {
                    None
                };
            }
            33 => *self = Self::default(),
            _ => return false,
        }
        true
    }
}
pub fn compare(v: u32) -> wgpu::CompareFunction {
    use wgpu::CompareFunction::*;
    match v {
        1 => Never,
        2 => Less,
        3 => Equal,
        4 => LessEqual,
        5 => Greater,
        6 => NotEqual,
        7 => GreaterEqual,
        _ => Always,
    }
}
pub fn stencil(v: u32) -> wgpu::StencilOperation {
    use wgpu::StencilOperation::*;
    match v {
        2 => Zero,
        3 => Replace,
        4 => IncrementClamp,
        5 => DecrementClamp,
        6 => Invert,
        7 => IncrementWrap,
        8 => DecrementWrap,
        _ => Keep,
    }
}
pub fn blend_factor(v: u32) -> wgpu::BlendFactor {
    use wgpu::BlendFactor::*;
    match v {
        1 => Zero,
        3 => Src,
        4 => OneMinusSrc,
        5 => SrcAlpha,
        6 => OneMinusSrcAlpha,
        7 => DstAlpha,
        8 => OneMinusDstAlpha,
        9 => Dst,
        10 => OneMinusDst,
        11 => SrcAlphaSaturated,
        14 => Constant,
        15 => OneMinusConstant,
        16 => Src1,
        17 => OneMinusSrc1,
        18 => Src1Alpha,
        19 => OneMinusSrc1Alpha,
        _ => One,
    }
}
pub fn blend_op(v: u32) -> wgpu::BlendOperation {
    use wgpu::BlendOperation::*;
    match v {
        2 => Subtract,
        3 => ReverseSubtract,
        4 => Min,
        5 => Max,
        _ => Add,
    }
}
pub fn vertex_format(v: u32) -> Option<wgpu::VertexFormat> {
    use wgpu::VertexFormat::*;
    Some(match v {
        2 => Float32x4,
        6 => Float32x3,
        16 => Float32x2,
        41 => Float32,
        3 => Uint32x4,
        7 => Uint32x3,
        17 => Uint32x2,
        42 => Uint32,
        4 => Sint32x4,
        8 => Sint32x3,
        18 => Sint32x2,
        43 => Sint32,
        10 => Float16x4,
        34 => Float16x2,
        11 => Unorm16x4,
        35 => Unorm16x2,
        12 => Uint16x4,
        36 => Uint16x2,
        13 => Snorm16x4,
        37 => Snorm16x2,
        14 => Sint16x4,
        38 => Sint16x2,
        28 | 87 => Unorm8x4,
        30 => Uint8x4,
        31 => Snorm8x4,
        32 => Sint8x4,
        49 => Unorm8x2,
        50 => Uint8x2,
        51 => Snorm8x2,
        52 => Sint8x2,
        24 => Unorm10_10_10_2,
        _ => return None,
    })
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            shader: [0; 3],
            layout: 0,
            topo: 4,
            vb: [[0; 3]; 16],
            ib: [0; 3],
            cb: [[[0; 3]; 16]; 3],
            srv: [[0; 128]; 3],
            smp: [[0; 16]; 3],
            uav: [[0; 8]; 3],
            rt: [[0; 4]; 8],
            ds: [0; 5],
            blend: 0,
            factor: [1.; 4],
            mask: u32::MAX,
            depth: 0,
            stencil_ref: 0,
            raster: 0,
            viewport: None,
            scissor: None,
        }
    }
}
