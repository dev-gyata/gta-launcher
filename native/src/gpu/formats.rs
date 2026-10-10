//! D3D11 DXGI translations, matching site/wgpu_worker.js.
use super::bc_decode::BcKind;
use wgpu::TextureFormat as F;
pub const BIND_SRV: u32 = 8;
pub const BIND_RT: u32 = 32;
pub const BIND_DS: u32 = 64;
pub const BIND_UAV: u32 = 128;
#[derive(Clone, Debug)]
pub struct Format {
    pub format: F,
    pub views: Vec<F>,
    pub decode: Option<BcKind>,
    pub a8: bool,
}
pub fn map_format(dxgi: u32, bind: u32, decode: bool) -> Format {
    let ds = bind & BIND_DS != 0;
    let mut m = Format {
        format: match dxgi {
            2 => F::Rgba32Float,
            9..=11 => F::Rgba16Float,
            16 => F::Rg32Float,
            23 | 24 => F::Rgb10a2Unorm,
            26 => F::Rg11b10Ufloat,
            27 | 28 | 65 => F::Rgba8Unorm,
            29 => F::Rgba8UnormSrgb,
            87 | 88 | 90 => F::Bgra8Unorm,
            91 => F::Bgra8UnormSrgb,
            33..=35 => F::Rg16Float,
            39 => {
                if ds {
                    F::Depth32Float
                } else {
                    F::R32Float
                }
            }
            40 => F::Depth32Float,
            41 => F::R32Float,
            19 | 20 => F::Depth32FloatStencil8,
            21 | 22 | 44..=47 => F::Depth24PlusStencil8,
            48 | 49 => F::Rg8Unorm,
            53 => {
                if ds {
                    F::Depth16Unorm
                } else {
                    F::R16Float
                }
            }
            54 => F::R16Float,
            55 | 56 => F::Depth16Unorm,
            60 | 61 => F::R8Unorm,
            63 => F::R8Snorm,
            51 => F::Rg8Snorm,
            31 => F::Rgba8Snorm,
            67 => F::Rgb9e5Ufloat,
            70 | 71 => F::Bc1RgbaUnorm,
            72 => F::Bc1RgbaUnormSrgb,
            73 | 74 => F::Bc2RgbaUnorm,
            75 => F::Bc2RgbaUnormSrgb,
            76 | 77 => F::Bc3RgbaUnorm,
            78 => F::Bc3RgbaUnormSrgb,
            79 | 80 => F::Bc4RUnorm,
            82 | 83 => F::Bc5RgUnorm,
            94 | 95 => F::Bc6hRgbUfloat,
            97 | 98 => F::Bc7RgbaUnorm,
            99 => F::Bc7RgbaUnormSrgb,
            _ => F::Rgba8Unorm,
        },
        views: vec![],
        decode: None,
        a8: dxgi == 65,
    };
    if m.format.is_srgb() {
        m.views.push(m.format.remove_srgb_suffix());
    } else if matches!(dxgi,27..=29|87|88|90|91|70..=78|97..=99) {
        m.views.push(m.format.add_srgb_suffix());
    }
    if decode && let Some(kind) = bc_kind(m.format) {
        let srgb = m.format.is_srgb();
        m.format = match kind {
            BcKind::Bc4 => F::R8Unorm,
            BcKind::Bc5 => F::Rg8Unorm,
            BcKind::Bc6h => F::Rgba16Float,
            _ => {
                if srgb {
                    F::Rgba8UnormSrgb
                } else {
                    F::Rgba8Unorm
                }
            }
        };
        if !m.views.is_empty() {
            m.views = vec![if srgb {
                F::Rgba8Unorm
            } else {
                F::Rgba8UnormSrgb
            }]
        };
        m.decode = Some(kind);
    }
    m
}
pub fn bc_kind(f: F) -> Option<BcKind> {
    Some(match f {
        F::Bc1RgbaUnorm | F::Bc1RgbaUnormSrgb => BcKind::Bc1,
        F::Bc2RgbaUnorm | F::Bc2RgbaUnormSrgb => BcKind::Bc2,
        F::Bc3RgbaUnorm | F::Bc3RgbaUnormSrgb => BcKind::Bc3,
        F::Bc4RUnorm => BcKind::Bc4,
        F::Bc5RgUnorm => BcKind::Bc5,
        F::Bc6hRgbUfloat => BcKind::Bc6h,
        F::Bc7RgbaUnorm | F::Bc7RgbaUnormSrgb => BcKind::Bc7,
        _ => return None,
    })
}
pub fn is_depth(f: F) -> bool {
    f.is_depth_stencil_format()
}
pub fn has_stencil(f: F) -> bool {
    matches!(
        f,
        F::Depth24PlusStencil8 | F::Depth32FloatStencil8 | F::Stencil8
    )
}
pub fn block_info(f: F) -> (u32, u32, u32) {
    let (w, h) = f.block_dimensions();
    (f.block_copy_size(None).unwrap_or(4), w, h)
}
pub fn texel_bytes(f: F) -> u32 {
    if bc_kind(f).is_some() {
        0
    } else {
        block_info(f).0
    }
}
pub fn vertex_format(n: u32) -> Option<wgpu::VertexFormat> {
    use wgpu::VertexFormat as V;
    Some(match n {
        2 => V::Float32x4,
        6 => V::Float32x3,
        16 => V::Float32x2,
        41 => V::Float32,
        3 => V::Uint32x4,
        7 => V::Uint32x3,
        17 => V::Uint32x2,
        42 => V::Uint32,
        4 => V::Sint32x4,
        8 => V::Sint32x3,
        18 => V::Sint32x2,
        43 => V::Sint32,
        10 => V::Float16x4,
        34 => V::Float16x2,
        11 => V::Unorm16x4,
        35 => V::Unorm16x2,
        12 => V::Uint16x4,
        36 => V::Uint16x2,
        13 => V::Snorm16x4,
        37 => V::Snorm16x2,
        14 => V::Sint16x4,
        38 => V::Sint16x2,
        28 => V::Unorm8x4,
        30 => V::Uint8x4,
        31 => V::Snorm8x4,
        32 => V::Sint8x4,
        49 => V::Unorm8x2,
        50 => V::Uint8x2,
        51 => V::Snorm8x2,
        52 => V::Sint8x2,
        87 => V::Unorm8x4Bgra,
        24 => V::Unorm10_10_10_2,
        _ => return None,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mappings() {
        assert_eq!(map_format(39, 64, false).format, F::Depth32Float);
        assert_eq!(map_format(39, 8, false).format, F::R32Float);
        assert_eq!(map_format(72, 8, true).format, F::Rgba8UnormSrgb);
        assert_eq!(map_format(83, 8, true).format, F::Rg8Unorm);
        assert_eq!(map_format(95, 8, true).format, F::Rgba16Float);
        assert_eq!(block_info(F::Bc1RgbaUnorm), (8, 4, 4));
    }
}
