//! Pure, zero-dependency bounded 3D mesh parsers (`.stl` Binary & ASCII, `.obj`, `.glb`)
//! for Clipvaz Wave 3 turntable previews (`RMP-08`).
//! Enforces strict file-size, vertex, and triangle ceilings before allocation.

/// Maximum 3D file size accepted for local preview parsing (16 MiB).
pub const MAX_3D_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum vertices stored in a preview mesh.
pub const MAX_3D_VERTICES: usize = 60_000;
/// Maximum triangles stored in a preview mesh.
pub const MAX_3D_TRIANGLES: usize = 80_000;

/// Supported 3D mesh format tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model3DFormat {
    Stl,
    Obj,
    Glb,
}

impl Model3DFormat {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stl => "STL",
            Self::Obj => "OBJ",
            Self::Glb => "GLB",
        }
    }
}

/// Unit-normalized triangle mesh centered at `(0, 0, 0)` with radius `<= 1.0`.
#[derive(Debug, Clone)]
pub struct Mesh3D {
    pub format: Model3DFormat,
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

/// Parses a 3D mesh from raw bytes based on filename extension (`.stl`, `.obj`, `.glb`).
pub fn parse_mesh_by_ext(path: &str, bytes: &[u8]) -> Option<Mesh3D> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_3D_FILE_BYTES {
        return None;
    }
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let mut mesh = match ext.as_str() {
        "stl" => parse_stl(bytes)?,
        "obj" => parse_obj(std::str::from_utf8(bytes).ok()?)?,
        "glb" => parse_glb(bytes)?,
        _ => return None,
    };
    if mesh.vertices.is_empty() || mesh.triangles.is_empty() {
        return None;
    }
    normalize_mesh(&mut mesh);
    Some(mesh)
}

/// Parses Binary or ASCII STL into a bounded `Mesh3D`.
pub fn parse_stl(bytes: &[u8]) -> Option<Mesh3D> {
    // Check Binary STL first: 80-byte header + u32 count + count * 50 bytes.
    if bytes.len() >= 84 {
        let count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        if count > 0
            && count <= MAX_3D_TRIANGLES
            && 84usize.saturating_add(count * 50) == bytes.len()
        {
            let mut vertices = Vec::with_capacity((count * 3).min(MAX_3D_VERTICES));
            let mut triangles = Vec::with_capacity(count);
            for i in 0..count {
                if vertices.len() + 3 > MAX_3D_VERTICES {
                    break;
                }
                let base = 84 + i * 50 + 12; // skip 12-byte normal
                let v0 = read_vec3_le(bytes, base)?;
                let v1 = read_vec3_le(bytes, base + 12)?;
                let v2 = read_vec3_le(bytes, base + 24)?;
                let idx = vertices.len() as u32;
                vertices.push(v0);
                vertices.push(v1);
                vertices.push(v2);
                triangles.push([idx, idx + 1, idx + 2]);
            }
            if !triangles.is_empty() {
                return Some(Mesh3D {
                    format: Model3DFormat::Stl,
                    vertices,
                    triangles,
                });
            }
        }
    }

    // Fallback: ASCII STL.
    let text = std::str::from_utf8(bytes).ok()?;
    let mut vertices = Vec::new();
    let mut triangles = Vec::new();
    let mut tri_verts: Vec<[f32; 3]> = Vec::with_capacity(3);
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("vertex ") {
            let mut nums = rest
                .split_whitespace()
                .filter_map(|s| s.parse::<f32>().ok());
            if let (Some(x), Some(y), Some(z)) = (nums.next(), nums.next(), nums.next())
                && x.is_finite()
                && y.is_finite()
                && z.is_finite()
            {
                tri_verts.push([x, y, z]);
                if tri_verts.len() == 3 {
                    if vertices.len() + 3 > MAX_3D_VERTICES || triangles.len() >= MAX_3D_TRIANGLES {
                        break;
                    }
                    let idx = vertices.len() as u32;
                    vertices.push(tri_verts[0]);
                    vertices.push(tri_verts[1]);
                    vertices.push(tri_verts[2]);
                    triangles.push([idx, idx + 1, idx + 2]);
                    tri_verts.clear();
                }
            }
        }
    }
    if triangles.is_empty() {
        return None;
    }
    Some(Mesh3D {
        format: Model3DFormat::Stl,
        vertices,
        triangles,
    })
}

/// Parses Wavefront `.obj` (`v` vertices and `f` faces, auto-triangulating quads/polygons).
pub fn parse_obj(text: &str) -> Option<Mesh3D> {
    let mut vertices = Vec::new();
    let mut triangles = Vec::new();
    let mut face_idx = Vec::with_capacity(8);

    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("v ") {
            if vertices.len() >= MAX_3D_VERTICES {
                continue;
            }
            let mut nums = rest
                .split_whitespace()
                .filter_map(|s| s.parse::<f32>().ok());
            if let (Some(x), Some(y), Some(z)) = (nums.next(), nums.next(), nums.next())
                && x.is_finite()
                && y.is_finite()
                && z.is_finite()
            {
                vertices.push([x, y, z]);
            }
        } else if let Some(rest) = t.strip_prefix("f ") {
            if triangles.len() >= MAX_3D_TRIANGLES {
                continue;
            }
            face_idx.clear();
            let vlen = vertices.len() as isize;
            for tok in rest.split_whitespace() {
                let first = tok.split('/').next().unwrap_or("");
                if let Ok(raw) = first.parse::<isize>() {
                    let resolved = if raw > 0 {
                        raw - 1
                    } else if raw < 0 {
                        vlen + raw
                    } else {
                        -1
                    };
                    if resolved >= 0 && resolved < vlen {
                        face_idx.push(resolved as u32);
                    }
                }
            }
            if face_idx.len() >= 3 {
                let anchor = face_idx[0];
                for pair in face_idx[1..].windows(2) {
                    if triangles.len() >= MAX_3D_TRIANGLES {
                        break;
                    }
                    triangles.push([anchor, pair[0], pair[1]]);
                }
            }
        }
    }
    if vertices.is_empty() || triangles.is_empty() {
        return None;
    }
    Some(Mesh3D {
        format: Model3DFormat::Obj,
        vertices,
        triangles,
    })
}

/// Parses all glTF 2.0 binary (`.glb`) mesh primitives (`POSITION` + optional `indices`)
/// strictly within `MAX_3D_VERTICES` and `MAX_3D_TRIANGLES`.
pub fn parse_glb(bytes: &[u8]) -> Option<Mesh3D> {
    // GLB header (12 bytes): magic "glTF" (0x46546C67), version 2, total length.
    if bytes.len() < 28 || &bytes[0..4] != b"glTF" {
        return None;
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != 2 {
        return None;
    }
    let json_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    if &bytes[16..20] != b"JSON" || 20usize.checked_add(json_len)? > bytes.len() {
        return None;
    }
    let json_str = std::str::from_utf8(&bytes[20..20 + json_len]).ok()?;
    let bin_hdr = 20 + json_len;
    if bin_hdr + 8 > bytes.len() || &bytes[bin_hdr + 4..bin_hdr + 8] != b"BIN\0" {
        return None;
    }
    let bin_len = u32::from_le_bytes([
        bytes[bin_hdr],
        bytes[bin_hdr + 1],
        bytes[bin_hdr + 2],
        bytes[bin_hdr + 3],
    ]) as usize;
    let bin_start = bin_hdr + 8;
    let bin_end = bin_start.checked_add(bin_len)?;
    if bin_end > bytes.len() {
        return None;
    }
    let bin = &bytes[bin_start..bin_end];

    let accessors = parse_json_object_array(json_str, "\"accessors\"")?;
    let views = parse_json_object_array(json_str, "\"bufferViews\"")?;

    // Collect every `"POSITION"` accessor paired with its primitive's optional `"indices"` accessor.
    let mut prim_specs: Vec<(usize, Option<usize>)> = Vec::new();
    if let Some(meshes) = parse_json_object_array(json_str, "\"meshes\"") {
        for mesh_obj in meshes {
            if let Some(prims) = parse_json_object_array(mesh_obj, "\"primitives\"") {
                for prim_obj in prims {
                    if let Some(pos_acc) = find_json_u32_after(prim_obj, "\"POSITION\"") {
                        let idx_acc =
                            find_json_u32_after(prim_obj, "\"indices\"").map(|v| v as usize);
                        prim_specs.push((pos_acc as usize, idx_acc));
                    }
                }
            }
        }
    }
    if prim_specs.is_empty() {
        let pos_acc = find_json_u32_after(json_str, "\"POSITION\"")? as usize;
        let idx_acc = find_json_u32_after(json_str, "\"indices\"").map(|v| v as usize);
        prim_specs.push((pos_acc, idx_acc));
    }

    let mut vertices = Vec::new();
    let mut triangles = Vec::new();

    for (pos_acc, idx_acc) in prim_specs {
        if vertices.len() >= MAX_3D_VERTICES || triangles.len() >= MAX_3D_TRIANGLES {
            break;
        }
        let Some(pos_obj) = accessors.get(pos_acc) else {
            continue;
        };
        if find_json_u32_after(pos_obj, "\"componentType\"") != Some(5126) {
            continue;
        }
        let Some(raw_v_count) = find_json_u32_after(pos_obj, "\"count\"") else {
            continue;
        };
        let remaining_v = MAX_3D_VERTICES - vertices.len();
        let v_count = (raw_v_count as usize).min(remaining_v);
        if v_count == 0 {
            continue;
        }
        let Some(pos_bv_idx) = find_json_u32_after(pos_obj, "\"bufferView\"") else {
            continue;
        };
        let pos_acc_off = find_json_u32_after(pos_obj, "\"byteOffset\"").unwrap_or(0) as usize;
        let Some(pos_bv) = views.get(pos_bv_idx as usize) else {
            continue;
        };
        let pos_bv_off = find_json_u32_after(pos_bv, "\"byteOffset\"").unwrap_or(0) as usize;
        let pos_stride = find_json_u32_after(pos_bv, "\"byteStride\"")
            .unwrap_or(12)
            .max(12) as usize;

        let base_v = vertices.len() as u32;
        let base_t = triangles.len();
        let mut prim_ok = true;
        for i in 0..v_count {
            let Some(off) = pos_bv_off
                .checked_add(pos_acc_off)
                .and_then(|b| b.checked_add(i.checked_mul(pos_stride)?))
            else {
                prim_ok = false;
                break;
            };
            let Some(v) = read_vec3_le(bin, off) else {
                prim_ok = false;
                break;
            };
            vertices.push(v);
        }
        if !prim_ok {
            vertices.truncate(base_v as usize);
            triangles.truncate(base_t);
            continue;
        }
        let local_vlen = v_count as u32;

        if let Some(ia) = idx_acc
            && let Some(idx_obj) = accessors.get(ia)
        {
            let Some(comp) = find_json_u32_after(idx_obj, "\"componentType\"") else {
                vertices.truncate(base_v as usize);
                continue;
            };
            let remaining_i = (MAX_3D_TRIANGLES - triangles.len()) * 3;
            let Some(raw_i_count) = find_json_u32_after(idx_obj, "\"count\"") else {
                vertices.truncate(base_v as usize);
                continue;
            };
            let i_count = (raw_i_count as usize).min(remaining_i);
            let Some(idx_bv_idx) = find_json_u32_after(idx_obj, "\"bufferView\"") else {
                vertices.truncate(base_v as usize);
                continue;
            };
            let idx_acc_off = find_json_u32_after(idx_obj, "\"byteOffset\"").unwrap_or(0) as usize;
            let Some(idx_bv) = views.get(idx_bv_idx as usize) else {
                vertices.truncate(base_v as usize);
                continue;
            };
            let idx_bv_off = find_json_u32_after(idx_bv, "\"byteOffset\"").unwrap_or(0) as usize;
            let Some(base) = idx_bv_off.checked_add(idx_acc_off) else {
                vertices.truncate(base_v as usize);
                continue;
            };
            let mut raw_idx = Vec::with_capacity(i_count);
            let mut idx_ok = true;
            for k in 0..i_count {
                let val = match comp {
                    5123 => base.checked_add(k * 2).and_then(|o| {
                        Some(u32::from(u16::from_le_bytes([
                            *bin.get(o)?,
                            *bin.get(o + 1)?,
                        ])))
                    }),
                    5125 => base.checked_add(k * 4).and_then(|o| {
                        Some(u32::from_le_bytes([
                            *bin.get(o)?,
                            *bin.get(o + 1)?,
                            *bin.get(o + 2)?,
                            *bin.get(o + 3)?,
                        ]))
                    }),
                    _ => None,
                };
                if let Some(v) = val {
                    raw_idx.push(v);
                } else {
                    idx_ok = false;
                    break;
                }
            }
            if !idx_ok {
                vertices.truncate(base_v as usize);
                triangles.truncate(base_t);
                continue;
            }
            for tri in raw_idx.as_chunks::<3>().0 {
                if tri[0] < local_vlen && tri[1] < local_vlen && tri[2] < local_vlen {
                    triangles.push([base_v + tri[0], base_v + tri[1], base_v + tri[2]]);
                }
            }
        } else {
            for i in (0..v_count.saturating_sub(2)).step_by(3) {
                if triangles.len() >= MAX_3D_TRIANGLES {
                    break;
                }
                triangles.push([
                    base_v + i as u32,
                    base_v + (i + 1) as u32,
                    base_v + (i + 2) as u32,
                ]);
            }
        }
    }

    if vertices.is_empty() || triangles.is_empty() {
        return None;
    }
    Some(Mesh3D {
        format: Model3DFormat::Glb,
        vertices,
        triangles,
    })
}

fn find_json_u32_after(s: &str, key: &str) -> Option<u32> {
    let pos = s.find(key)?;
    let after = &s[pos + key.len()..];
    let colon = after.find(':')?;
    let digits = after[colon + 1..].trim_start();
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse::<u32>().ok()
}

fn parse_json_object_array<'a>(s: &'a str, key: &str) -> Option<Vec<&'a str>> {
    let pos = s.find(key)?;
    let after = &s[pos + key.len()..];
    let arr_start = after.find('[')?;
    let body = &after[arr_start + 1..];
    let mut objs = Vec::new();
    let mut depth = 0i32;
    let mut obj_start = None;
    for (idx, ch) in body.char_indices() {
        match ch {
            '{' => {
                if depth == 0 {
                    obj_start = Some(idx);
                }
                depth += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0
                    && let Some(st) = obj_start.take()
                {
                    objs.push(&body[st..=idx]);
                }
            }
            ']' if depth == 0 => break,
            _ => {}
        }
    }
    Some(objs)
}

fn read_vec3_le(b: &[u8], off: usize) -> Option<[f32; 3]> {
    let s = b.get(off..off + 12)?;
    let x = f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let y = f32::from_le_bytes([s[4], s[5], s[6], s[7]]);
    let z = f32::from_le_bytes([s[8], s[9], s[10], s[11]]);
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some([x, y, z])
    } else {
        None
    }
}

fn normalize_mesh(mesh: &mut Mesh3D) {
    let mut min_v = [f32::MAX; 3];
    let mut max_v = [f32::MIN; 3];
    for v in &mesh.vertices {
        for k in 0..3 {
            min_v[k] = min_v[k].min(v[k]);
            max_v[k] = max_v[k].max(v[k]);
        }
    }
    let center = [
        (min_v[0] + max_v[0]) * 0.5,
        (min_v[1] + max_v[1]) * 0.5,
        (min_v[2] + max_v[2]) * 0.5,
    ];
    let mut max_r2 = 0.0f32;
    for v in &mut mesh.vertices {
        v[0] -= center[0];
        v[1] -= center[1];
        v[2] -= center[2];
        max_r2 = max_r2.max(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
    }
    let scale = if max_r2 > 1e-12 {
        1.0 / max_r2.sqrt()
    } else {
        1.0
    };
    for v in &mut mesh.vertices {
        v[0] *= scale;
        v[1] *= scale;
        v[2] *= scale;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ascii_stl_binary_stl_and_obj_quads_with_normalization() {
        let ascii_stl = "solid tri\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 10 0 0\nvertex 0 10 0\nendloop\nendfacet\nendsolid tri\n";
        let m1 = parse_mesh_by_ext("part.stl", ascii_stl.as_bytes()).expect("ascii stl");
        assert_eq!(m1.format, Model3DFormat::Stl);
        assert_eq!(m1.triangles.len(), 1);
        for v in &m1.vertices {
            let r = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            assert!(r <= 1.001);
        }

        // Binary STL with 1 triangle
        let mut bin = vec![0u8; 84 + 50];
        bin[80..84].copy_from_slice(&1u32.to_le_bytes());
        bin[96..100].copy_from_slice(&0.0f32.to_le_bytes());
        bin[108..112].copy_from_slice(&2.0f32.to_le_bytes());
        bin[124..128].copy_from_slice(&2.0f32.to_le_bytes());
        let m2 = parse_mesh_by_ext("cube.STL", &bin).expect("binary stl");
        assert_eq!(m2.triangles.len(), 1);

        // Wavefront OBJ quad -> 2 triangles
        let obj = "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1/1 2/2 3/3 4/4\n";
        let m3 = parse_mesh_by_ext("quad.obj", obj.as_bytes()).expect("obj");
        assert_eq!(m3.format, Model3DFormat::Obj);
        assert_eq!(m3.vertices.len(), 4);
        assert_eq!(m3.triangles.len(), 2);

        assert!(parse_mesh_by_ext("bad.stl", b"not valid").is_none());
    }

    #[test]
    fn parses_multi_primitive_glb_and_rejects_bad_offsets() {
        let mut json = br#"{"meshes":[{"primitives":[{"attributes":{"POSITION":0}},{"attributes":{"POSITION":1}}]}],"accessors":[{"bufferView":0,"componentType":5126,"count":3},{"bufferView":1,"componentType":5126,"count":3}],"bufferViews":[{"byteOffset":0,"byteLength":36},{"byteOffset":36,"byteLength":36}]}"#.to_vec();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let mut bin = Vec::with_capacity(72);
        for p in [
            [0.0f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [2.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            [2.0, 1.0, 0.0],
        ] {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let total = 12 + 8 + json.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);

        let mesh = parse_glb(&glb).expect("multi-primitive glb");
        assert_eq!(mesh.vertices.len(), 6);
        assert_eq!(mesh.triangles.len(), 2);

        // Truncated BIN rejects cleanly.
        glb.truncate(glb.len() - 4);
        assert!(parse_glb(&glb).is_none());
    }
}
