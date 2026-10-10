//! WGSL reflection and variants, ported from site/wgpu_worker.js.
use crate::engine::RunConfig;
use anyhow::Result;
use regex::{Captures, Regex};
use serde_json::Value;
use std::{collections::HashMap, path::PathBuf};
#[derive(Clone, Debug)]
pub struct Binding {
    pub group: u32,
    pub binding: u32,
    pub kind: String,
    pub ty: String,
    pub dim: wgpu::TextureViewDimension,
    pub sample: wgpu::TextureSampleType,
    pub ms: bool,
    pub format: Option<wgpu::TextureFormat>,
}
#[derive(Clone)]
pub struct Member {
    pub binding: u32,
    pub size: usize,
    pub offset: usize,
}
#[derive(Clone)]
pub struct Pack {
    pub members: Vec<Member>,
    pub size: usize,
}
#[derive(Clone)]
pub struct Shader {
    pub hash: String,
    pub sig: Vec<[u32; 4]>,
    /// Shared: a draw looks its programs up twice and must not copy the WGSL text each time.
    pub program: Option<std::sync::Arc<Program>>,
}
#[derive(Clone)]
pub struct Program {
    pub text: String,
    pub label: String,
    pub bindings: Vec<Binding>,
    pub outputs: Vec<u32>,
    pub pack: Option<Pack>,
    pub consts: Option<wgpu::Buffer>,
    pub vid: bool,
    pub iid: bool,
}
fn re(s: &str) -> Regex {
    static REGEXES: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Regex>>> =
        std::sync::OnceLock::new();
    let mut cache = REGEXES.get_or_init(Default::default).lock().unwrap();
    cache
        .entry(s.to_string())
        .or_insert_with(|| Regex::new(s).unwrap())
        .clone()
}
pub fn dimension(s: &str) -> wgpu::TextureViewDimension {
    use wgpu::TextureViewDimension::*;
    match s {
        "1d" => D1,
        "2d_array" | "2d-array" => D2Array,
        "3d" => D3,
        "cube" => Cube,
        "cube_array" | "cube-array" => CubeArray,
        _ => D2,
    }
}
pub fn parse(text: &str) -> (Vec<Binding>, Vec<u32>) {
    let mut bs = Vec::new();
    for c in
        re(r"@group\((\d+)u?\)\s*@binding\((\d+)u?\)\s*var(?:<([^>]*)>)?\s+(\w+)\s*:\s*([^;]+);")
            .captures_iter(text)
    {
        let space = c.get(3).map_or("", |m| m.as_str()).replace(' ', "");
        let ty = c[5].trim().to_string();
        let mut b = Binding {
            group: c[1].parse().unwrap(),
            binding: c[2].parse().unwrap(),
            kind: String::new(),
            ty: ty.clone(),
            dim: dimension("2d"),
            sample: wgpu::TextureSampleType::Float { filterable: true },
            ms: false,
            format: None,
        };
        b.kind = if space == "uniform" {
            "uniform"
        } else if space.starts_with("storage") {
            if space.contains("read_write") {
                "storage"
            } else {
                "read-only-storage"
            }
        } else if ty == "sampler" {
            "sampler"
        } else if ty == "sampler_comparison" {
            "sampler-comparison"
        } else {
            "texture"
        }
        .into();
        if b.kind == "texture"
            && let Some(t) = re(r"^texture_(\w+?)(?:<([^>]*)>)?$").captures(&ty)
        {
            let name = &t[1];
            let arg = t.get(2).map_or("f32", |m| m.as_str());
            if let Some(dim) = name.strip_prefix("storage_") {
                b.kind = "storage-texture".into();
                b.dim = dimension(dim);
                b.format = Some(storage_format(arg.split(',').next().unwrap().trim()));
            } else if let Some(dim) = name.strip_prefix("depth_") {
                b.dim = dimension(dim);
                b.sample = wgpu::TextureSampleType::Depth;
            } else if name.starts_with("multisampled_") {
                b.ms = true;
                b.sample = wgpu::TextureSampleType::Float { filterable: false };
            } else {
                b.dim = dimension(name);
                b.sample = match arg {
                    "u32" => wgpu::TextureSampleType::Uint,
                    "i32" => wgpu::TextureSampleType::Sint,
                    _ => wgpu::TextureSampleType::Float { filterable: true },
                };
            }
        }
        bs.push(b);
    }
    let mut outputs = Vec::new();
    if let Some(sig) =
        re(r"@fragment\s*fn\s+main\s*\((?:[^()]|\([^)]*\))*\)\s*->\s*([^\{]+)\{").captures(text)
    {
        let ret = sig[1].trim();
        let body = if ret.contains("@location") {
            ret.to_string()
        } else {
            re(&format!(
                r"struct\s+{}\s*\{{([^}}]*)\}}",
                regex::escape(ret)
            ))
            .captures(text)
            .map_or(String::new(), |m| m[1].to_string())
        };
        outputs = locations(&body);
    }
    (bs, outputs)
}
fn locations(t: &str) -> Vec<u32> {
    re(r"@location\((\d+)u?\)")
        .captures_iter(t)
        .map(|c| c[1].parse().unwrap())
        .collect()
}
pub fn pack_uniforms(text: &str) -> (String, Option<Pack>) {
    let mut members = Vec::new();
    let mut group = 0;
    let mut out =
        re(r"@group\((\d+)u?\)\s*@binding\((\d+)u?\)\s*var<uniform>\s+(\w+)\s*:\s*(\w+)\s*;")
            .replace_all(text, |c: &Captures| {
                let binding = c[2].parse::<u32>().unwrap();
                if binding == 15 {
                    return c[0].to_string();
                }
                group = c[1].parse::<u32>().unwrap();
                let st = re(&format!(r"struct\s+{}\s*\{{([^}}]*)\}}", &c[4]));
                let size = st
                    .captures(text)
                    .and_then(|s| {
                        re(r"array<[^>]*>,\s*(\d+)u?>")
                            .captures(&s[1])
                            .map(|a| a[1].parse::<usize>().unwrap() * 16)
                    })
                    .unwrap_or(16);
                members.push((binding, c[3].to_string(), c[4].to_string(), size));
                String::new()
            })
            .into_owned();
    if members.is_empty() {
        return (out, None);
    }
    members.sort_by_key(|m| m.0);
    let mut offset = 0;
    let mut packed = Vec::new();
    for m in &members {
        out = re(&format!(r"\b{}\b", m.1))
            .replace_all(&out, format!("cbpack_v.{}", m.1))
            .into_owned();
        packed.push(Member {
            binding: m.0,
            size: m.3,
            offset,
        });
        offset += m.3;
    }
    let st = format!(
        "struct cbpack_t {{\n{}\n}}\n@group({group}u) @binding(0u) var<uniform> cbpack_v : cbpack_t;\n",
        members
            .iter()
            .map(|m| format!("  {} : {},", m.1, m.2))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let at = re(r"\n(?:@\w+|fn)\s")
        .find(&out)
        .map_or(out.len(), |m| m.start());
    out.insert_str(at, &format!("\n{st}"));
    (
        out,
        Some(Pack {
            members: packed,
            size: offset,
        }),
    )
}
fn stage_body(text: &str, vertex: bool) -> Option<(usize, usize)> {
    if vertex {
        let c = re(r"@vertex\s*fn\s+main\s*\([\s\S]*?\)\s*->\s*(\w+)\s*\{").captures(text)?;
        let s = re(&format!(r"struct\s+{}\s*\{{([^}}]*)\}}", &c[1]));
        let m = s.captures(text)?.get(1)?;
        Some((m.start(), m.end()))
    } else {
        let c = re(r"@fragment\s*fn\s+main\s*\(([\s\S]*?)\)\s*->").captures(text)?;
        let m = c.get(1)?;
        Some((m.start(), m.end()))
    }
}
fn remap(text: &str, vertex: bool, map: &HashMap<u32, u32>) -> String {
    let Some((a, b)) = stage_body(text, vertex) else {
        return text.into();
    };
    let body = re(r"@location\((\d+)(u?)\)").replace_all(&text[a..b], |c: &Captures| {
        map.get(&c[1].parse::<u32>().unwrap())
            .map_or_else(|| c[0].to_string(), |n| format!("@location({n}{})", &c[2]))
    });
    format!("{}{}{}", &text[..a], body, &text[b..])
}
pub fn variants(v: &Program, p: Option<&Program>, max: u32, a2c: bool) -> (String, Option<String>) {
    let flat = p
        .map(|p| {
            re(r"@location\((\d+)u?\)\s*@interpolate\(flat[^)]*\)")
                .captures_iter(&p.text)
                .map(|c| c[1].parse::<u32>().unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut vt = re(r"@location\((\d+)u\)(\s*\n\s*\w+\s*:)")
        .replace_all(&v.text, |c: &Captures| {
            if flat.contains(&c[1].parse().unwrap()) {
                format!("@location({}u) @interpolate(flat){}", &c[1], &c[2])
            } else {
                c[0].into()
            }
        })
        .into_owned();
    let lim = max - u32::from(v.text.contains("@builtin(clip_distances)"));
    let outs = stage_body(&v.text, true).map_or(Vec::new(), |(a, b)| locations(&v.text[a..b]));
    let ins = p
        .and_then(|p| stage_body(&p.text, false).map(|(a, b)| locations(&p.text[a..b])))
        .unwrap_or_default();
    let mut used = outs
        .iter()
        .chain(ins.iter())
        .copied()
        .filter(|n| *n < lim)
        .collect::<Vec<_>>();
    let mut map = HashMap::new();
    for l in outs {
        if l >= lim
            && let Some(free) = (0..lim).find(|n| !used.contains(n))
        {
            map.insert(l, free);
            used.push(free);
        }
    }
    vt = remap(&vt, true, &map);
    let pt = p.map(|p| {
        let t = if a2c {
            re(r"(\n\s*main_inner\([^;]*\);)")
                .replace(&p.text, "$1\n if (o0.w < 0.5f) { discard; }")
                .into_owned()
        } else {
            p.text.clone()
        };
        remap(&t, false, &map)
    });
    (vt, pt)
}
pub struct Sources {
    index: Value,
    dir: PathBuf,
    url: Option<String>,
    cache: HashMap<String, Program>,
}
impl Sources {
    pub fn new(c: &RunConfig) -> Result<Self> {
        Ok(Self {
            index: serde_json::from_str(include_str!("../../../site/shader-index.json"))?,
            dir: c.build_dir.join("shaders"),
            url: c
                .data
                .url
                .as_ref()
                .map(|s| format!("{}/b/8b0b5899ed/shaders", s.trim_end_matches('/'))),
            cache: HashMap::new(),
        })
    }
    fn read(&self, file: &str) -> Result<String> {
        let p = self.dir.join(file);
        if p.is_file() {
            return Ok(std::fs::read_to_string(p)?);
        }
        let url = self
            .url
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("shader file missing: {}", p.display()))?;
        Ok(ureq::get(format!("{url}/{file}"))
            .call()?
            .body_mut()
            .read_to_string()?)
    }
    pub fn load(
        &mut self,
        hash: &str,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Option<Program>> {
        if let Some(p) = self.cache.get(hash) {
            return Ok(Some(p.clone()));
        }
        let rec = &self.index[hash];
        if rec["ok"] != true {
            return Ok(None);
        }
        let (text, pack) = pack_uniforms(&fix_clip_return(&self.read(&format!("{hash}.wgsl"))?));
        let (bindings, outputs) = parse(&text);
        let consts = if rec["consts"] == true {
            let values: Vec<u32> =
                serde_json::from_str(&self.read(&format!("{hash}.consts.json"))?)?;
            let mut bytes = vec![0; 16 * values.len().max(1)];
            for (i, n) in values.iter().enumerate() {
                bytes[i * 16..i * 16 + 4].copy_from_slice(&n.to_le_bytes());
            }
            let b = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("special constants"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&b, 0, &bytes);
            Some(b)
        } else {
            None
        };
        let p = Program {
            vid: re(r"\bvertex_index\b").is_match(&text),
            iid: re(r"\binstance_index\b").is_match(&text),
            text,
            label: format!(
                "{}::{}",
                rec["effect"].as_str().unwrap_or(hash),
                rec["program"].as_str().unwrap_or("")
            ),
            bindings,
            outputs,
            pack,
            consts,
        };
        self.cache.insert(hash.into(), p.clone());
        Ok(Some(p))
    }
}

pub fn storage_format(s: &str) -> wgpu::TextureFormat {
    use wgpu::TextureFormat::*;
    match s {
        "r32float" => R32Float,
        "r32uint" => R32Uint,
        "r32sint" => R32Sint,
        "rg32float" => Rg32Float,
        "rg32uint" => Rg32Uint,
        "rg32sint" => Rg32Sint,
        "rgba32float" => Rgba32Float,
        "rgba32uint" => Rgba32Uint,
        "rgba32sint" => Rgba32Sint,
        "rgba16float" => Rgba16Float,
        "rg16float" => Rg16Float,
        "rgba8uint" => Rgba8Uint,
        "rgba8sint" => Rgba8Sint,
        "bgra8unorm" => Bgra8Unorm,
        _ => Rgba8Unorm,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packs_constant_buffers_in_binding_order() {
        let text = "struct A { data: array<vec4<f32>, 3u>, }\nstruct B { data: array<vec4<u32>, 2u>, }\n@group(1u) @binding(4u) var<uniform> fourth : B;\n@group(1u) @binding(2u) var<uniform> second : A;\n@group(1u) @binding(15u) var<uniform> special : B;\nfn f() { let value = second.data[0u] + vec4f(fourth.data[0u]); }";
        let (text, pack) = pack_uniforms(text);
        let pack = pack.unwrap();
        assert_eq!(pack.size, 80);
        assert_eq!(pack.members[0].binding, 2);
        assert_eq!(pack.members[1].offset, 48);
        assert!(text.contains("cbpack_v.second.data"));
        assert!(text.contains("cbpack_v.fourth.data"));
        let (bs, _) = parse(&text);
        assert_eq!(bs.iter().filter(|b| b.kind == "uniform").count(), 2);
        assert!(bs.iter().any(|b| b.binding == 15));
    }
    #[test]
    fn only_remaps_vertex_outputs_and_fragment_inputs() {
        let vertex = "struct Out { @builtin(position) p: vec4f, @location(15u) color: vec4f, }\n@vertex fn main(@location(15u) value: vec4f) -> Out { return Out(value,value); }";
        let fragment =
            "@fragment fn main(@location(15u) color: vec4f) -> @location(0u) vec4f {return color;}";
        let mut map = HashMap::new();
        map.insert(15, 2);
        let v = remap(vertex, true, &map);
        let p = remap(fragment, false, &map);
        assert!(v.contains("@location(2u) color"));
        assert!(v.contains("@location(15u) value"));
        assert!(p.contains("@location(2u) color"));
        assert!(p.contains("-> @location(0u)"));
    }
}
/// Worker's Metal workaround: construct a clip-distance output member by member.
/// It also keeps the native and browser WGSL variants directly comparable.
pub fn fix_clip_return(text: &str) -> String {
    if !text.contains("@builtin(clip_distances)") {
        return text.into();
    }
    let Some(sm) = re(r"struct (\w+) \{([^}]*@builtin\(clip_distances\)[^}]*)\}").captures(text)
    else {
        return text.into();
    };
    let mut members = Vec::new();
    for line in sm[2].lines() {
        if let Some(m) = re(r"^\s*(\w+)\s*:\s*(.+?),?\s*$").captures(line) {
            let ty = m[2].trim().trim_end_matches(',');
            let len = re(r"^array<f32,\s*(\d+)u?>$")
                .captures(ty)
                .map(|c| c[1].parse::<usize>().unwrap());
            members.push((m[1].to_string(), len));
        }
    }
    let Some(rm) = re(&format!(r"return {}\(([^;]*)\);", &sm[1])).captures(text) else {
        return text.into();
    };
    let mut args = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    for ch in rm[1].chars() {
        if ch == '(' || ch == '<' {
            depth += 1;
        }
        if ch == ')' || ch == '>' {
            depth -= 1;
        }
        if ch == ',' && depth == 0 {
            args.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        args.push(cur.trim().into());
    }
    if args.len() != members.len() {
        return text.into();
    }
    let mut out = format!("var tint_clip_out : {};\n", &sm[1]);
    for (i, (name, len)) in members.iter().enumerate() {
        if let Some(len) = len {
            for k in 0..*len {
                out += &format!("  tint_clip_out.{name}[{k}u] = ({})[{k}u];\n", args[i]);
            }
        } else {
            out += &format!("  tint_clip_out.{name} = {};\n", args[i]);
        }
    }
    out += "  return tint_clip_out;";
    text.replacen(&rm[0], &out, 1)
}
#[cfg(test)]
mod mirror_validation {
    use super::*;
    /// Opt in to testing the supplied mirror. Never copies proprietary sources into the repository.
    #[test]
    fn all_available_mirror_shaders_validate_after_rewriting() {
        let Ok(dir) = std::env::var("PG_SHADER_TEST_DIR") else {
            return;
        };
        let idx: Value =
            serde_json::from_str(include_str!("../../../site/shader-index.json")).unwrap();
        let mut count = 0;
        let mut failures = Vec::new();
        for (hash, rec) in idx.as_object().unwrap() {
            if rec["ok"] != true {
                continue;
            }
            let path = std::path::Path::new(&dir).join(format!("{hash}.wgsl"));
            if !path.is_file() {
                continue;
            }
            let src = std::fs::read_to_string(path).unwrap();
            let (text, _) = pack_uniforms(&fix_clip_return(&src));
            match naga::front::wgsl::parse_str(&text) {
                Ok(module) => {
                    let mut validator = naga::valid::Validator::new(
                        naga::valid::ValidationFlags::all(),
                        naga::valid::Capabilities::all(),
                    );
                    if let Err(e) = validator.validate(&module) {
                        failures.push(format!("{hash}: {e:?}"));
                    }
                }
                Err(e) => failures.push(format!("{hash}: {}", e.emit_to_string(&text))),
            }
            count += 1;
        }
        eprintln!("Validated {count} mirror WGSL sources after native rewriting");
        assert!(
            count > 100,
            "shader directory contains too few test sources"
        );
        assert!(
            failures.is_empty(),
            "{} shader failures:\n{}",
            failures.len(),
            failures
                .iter()
                .take(20)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
#[cfg(test)]
mod worker_parity {
    use super::*;
    use sha2::{Digest, Sha256};
    #[test]
    fn mirror_uniform_rewriting_matches_our_worker_byte_exactly() {
        let Ok(dir) = std::env::var("PG_SHADER_TEST_DIR") else {
            return;
        };
        let worker =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../site/wgpu_worker.js");
        let script = r#"const fs=require('fs'),crypto=require('crypto');const source=fs.readFileSync(process.argv[1],'utf8');eval(source.slice(source.indexOf('function packUniforms('),source.indexOf('// ---- shaders')));const result={};for(const f of fs.readdirSync(process.argv[2])){if(!f.endsWith('.wgsl'))continue;const text=packUniforms(fs.readFileSync(process.argv[2]+'/'+f,'utf8')).text;result[f]=crypto.createHash('sha256').update(text).digest('hex');}process.stdout.write(JSON.stringify(result));"#;
        let output = std::process::Command::new("node")
            .arg("-e")
            .arg(script)
            .arg(worker)
            .arg(&dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected: HashMap<String, String> = serde_json::from_slice(&output.stdout).unwrap();
        let mut failures = Vec::new();
        for (file, hash) in &expected {
            let src = std::fs::read_to_string(std::path::Path::new(&dir).join(file)).unwrap();
            let (text, _) = pack_uniforms(&src);
            let actual = format!("{:x}", Sha256::digest(text.as_bytes()));
            if &actual != hash {
                failures.push(file.clone());
            }
        }
        eprintln!(
            "Compared native uniform packing against our JS worker for {} shaders",
            expected.len()
        );
        assert!(
            failures.is_empty(),
            "{} parity mismatches: {:?}",
            failures.len(),
            failures.iter().take(20).collect::<Vec<_>>()
        );
    }
}
