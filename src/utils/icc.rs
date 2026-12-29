use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{bail, ensure, Context};
use glam::{DMat3, DVec3};

/// Standard IEC 61966-2-1 sRGB primaries (D65) adapted to the ICC D50 PCS
/// white point `(0x0000f6d6/65536, 1.0, 0x0000d32d/65536)` via the Bradford
/// chromatic adaptation transform (D = 1.0, full adaptation).
///
/// Column-major: col 0 = Red, col 1 = Green, col 2 = Blue.
const M_SRGB_D50: DMat3 = DMat3::from_cols_array(&[
    // Red
    0.43604204, 0.22248482, 0.01392028, // Green
    0.38511413, 0.71690455, 0.09706760, // Blue
    0.14304671, 0.06061063, 0.71391751,
]);

/// Linux DRM `struct drm_color_lut`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct DrmColorLut {
    pub red: u16,
    pub green: u16,
    pub blue: u16,
    pub reserved: u16,
}

/// Linux DRM `struct drm_color_ctm`.
///
/// Row-major 3x3 matrix in S31.32 sign-magnitude (NOT two's complement) format.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct DrmColorCtm {
    pub matrix: [u64; 9],
}

/// Parsed display ICC profile supporting Matrix-Shaper profiles (ICC v2/v4)
/// and optional `vcgt` 1D calibration tables.
///
/// Produces a Relative Colorimetric (Bradford, full adaptation D = 1.0)
/// hardware color pipeline:
/// `DEGAMMA_LUT (sRGB EOTF) -> CTM (sRGB -> Display linear) -> GAMMA_LUT (Display OETF [+ VCGT] [+
/// client gamma])`.
#[derive(Debug, Clone, PartialEq)]
pub struct IccProfile {
    /// Row-major 3x3 matrix mapping linear sRGB to linear display RGB.
    ctm: [f64; 9],
    /// Display EOTF per channel (we invert these to form the OETF in `GAMMA_LUT`).
    r_trc: ToneCurve,
    g_trc: ToneCurve,
    b_trc: ToneCurve,
    /// Optional 1D Video Card Gamma Table applied after the display OETF.
    vcgt: Option<[VcgtChannel; 3]>,
}

#[derive(Debug, Clone, PartialEq)]
enum ToneCurve {
    Identity,
    Gamma(f64),
    Parametric { func_type: u16, params: [f64; 7] },
    Table(Vec<f64>),
}

#[derive(Debug, Clone, PartialEq)]
enum VcgtChannel {
    Table(Vec<f64>),
    Formula { gamma: f64, min: f64, max: f64 },
}

impl IccProfile {
    pub fn from_file(path: &Path) -> anyhow::Result<Self> {
        let data = fs::read(path)
            .with_context(|| format!("failed to read ICC profile {}", path.display()))?;
        Self::from_bytes(&data)
            .with_context(|| format!("failed to parse ICC profile {}", path.display()))
    }

    pub fn from_bytes(data: &[u8]) -> anyhow::Result<Self> {
        ensure!(
            data.len() >= 132,
            "ICC profile too short ({} bytes)",
            data.len()
        );
        ensure!(&data[36..40] == b"acsp", "invalid ICC profile signature");

        let color_space = &data[16..20];
        ensure!(
            color_space == b"RGB ",
            "unsupported ICC color space {:?} (expected RGB)",
            String::from_utf8_lossy(color_space)
        );

        let pcs = &data[20..24];
        ensure!(
            pcs == b"XYZ ",
            "unsupported ICC PCS {:?} (expected XYZ)",
            String::from_utf8_lossy(pcs)
        );

        let tag_count = read_u32_be(data, 128)? as usize;
        let tag_table_end = 132usize
            .checked_add(tag_count.checked_mul(12).context("tag count overflow")?)
            .context("tag table overflow")?;
        ensure!(
            tag_table_end <= data.len(),
            "ICC tag table truncated (need {tag_table_end} bytes, have {})",
            data.len()
        );

        let mut tags: HashMap<[u8; 4], &[u8]> = HashMap::with_capacity(tag_count);
        for i in 0..tag_count {
            let entry = 132 + i * 12;
            let sig: [u8; 4] = data[entry..entry + 4].try_into().unwrap();
            let offset = read_u32_be(data, entry + 4)? as usize;
            let size = read_u32_be(data, entry + 8)? as usize;
            let end = offset.checked_add(size).context("ICC tag range overflow")?;
            ensure!(
                end <= data.len(),
                "ICC tag {:?} out of bounds ({offset}..{end}, file len {})",
                String::from_utf8_lossy(&sig),
                data.len()
            );
            tags.insert(sig, &data[offset..end]);
        }

        let r_xyz = parse_xyz_tag(tags.get(b"rXYZ").context("missing rXYZ tag")?)?;
        let g_xyz = parse_xyz_tag(tags.get(b"gXYZ").context("missing gXYZ tag")?)?;
        let b_xyz = parse_xyz_tag(tags.get(b"bXYZ").context("missing bXYZ tag")?)?;

        let m_disp_d50 = DMat3::from_cols(r_xyz, g_xyz, b_xyz);
        let det = m_disp_d50.determinant();
        ensure!(
            det.is_finite() && det.abs() > 1e-6,
            "degenerate display primary matrix (determinant = {det})"
        );

        // Relative Colorimetric CTM in ICC D50 PCS (Bradford, D = 1.0):
        // linear_display_rgb = M_disp_D50^-1 * M_sRGB_D50 * linear_srgb
        let m_ctm = m_disp_d50.inverse() * M_SRGB_D50;
        let ctm = [
            m_ctm.col(0).x,
            m_ctm.col(1).x,
            m_ctm.col(2).x,
            m_ctm.col(0).y,
            m_ctm.col(1).y,
            m_ctm.col(2).y,
            m_ctm.col(0).z,
            m_ctm.col(1).z,
            m_ctm.col(2).z,
        ];
        ensure!(
            ctm.iter().all(|v| v.is_finite()),
            "non-finite entry in computed CTM"
        );

        let r_trc = parse_trc_tag(tags.get(b"rTRC").context("missing rTRC tag")?)?;
        let g_trc = parse_trc_tag(tags.get(b"gTRC").context("missing gTRC tag")?)?;
        let b_trc = parse_trc_tag(tags.get(b"bTRC").context("missing bTRC tag")?)?;

        let vcgt = match tags.get(b"vcgt") {
            Some(tag) => Some(parse_vcgt_tag(tag).context("invalid vcgt tag")?),
            None => None,
        };

        Ok(Self {
            ctm,
            r_trc,
            g_trc,
            b_trc,
            vcgt,
        })
    }

    /// Returns the row-major 3x3 floating-point CTM (`linear sRGB -> linear display RGB`).
    pub fn ctm(&self) -> [f64; 9] {
        self.ctm
    }

    /// Encodes the 3x3 CTM in Linux DRM S31.32 sign-magnitude format.
    pub fn drm_ctm(&self) -> DrmColorCtm {
        let mut matrix = [0u64; 9];
        for (dst, &val) in matrix.iter_mut().zip(self.ctm.iter()) {
            *dst = f64_to_drm_s31_32(val);
        }
        DrmColorCtm { matrix }
    }

    /// Builds the `DEGAMMA_LUT` converting sRGB-encoded framebuffer values into linear light.
    pub fn build_degamma_lut(&self, size: usize) -> Vec<DrmColorLut> {
        if size == 0 {
            return Vec::new();
        }
        let denom = if size > 1 { (size - 1) as f64 } else { 1.0 };
        let mut lut = Vec::with_capacity(size);
        for i in 0..size {
            let x = i as f64 / denom;
            let linear = srgb_eotf(x);
            let v = unit_to_u16(linear);
            lut.push(DrmColorLut {
                red: v,
                green: v,
                blue: v,
                reserved: 0,
            });
        }
        lut
    }

    /// Builds the `GAMMA_LUT` converting linear display RGB into display-encoded values
    /// (Display OETF -> optional VCGT -> optional external `wlr-gamma-control` client ramp).
    pub fn build_gamma_lut(
        &self,
        size: usize,
        client_ramp: Option<&[u16]>,
    ) -> anyhow::Result<Vec<DrmColorLut>> {
        if size == 0 {
            return Ok(Vec::new());
        }

        let client_channels = if let Some(ramp) = client_ramp {
            ensure!(
                ramp.len() % 3 == 0 && !ramp.is_empty(),
                "invalid client gamma ramp length {}",
                ramp.len()
            );
            let ch_len = ramp.len() / 3;
            let (r, rest) = ramp.split_at(ch_len);
            let (g, b) = rest.split_at(ch_len);
            Some((r, g, b))
        } else {
            None
        };

        let denom = if size > 1 { (size - 1) as f64 } else { 1.0 };
        let mut lut = Vec::with_capacity(size);

        // Fast path: identical TRC across all channels, no VCGT, no client ramp.
        if self.r_trc == self.g_trc
            && self.g_trc == self.b_trc
            && self.vcgt.is_none()
            && client_channels.is_none()
        {
            for i in 0..size {
                let linear = i as f64 / denom;
                let encoded = self.r_trc.eval_oetf(linear);
                let v = unit_to_u16(encoded);
                lut.push(DrmColorLut {
                    red: v,
                    green: v,
                    blue: v,
                    reserved: 0,
                });
            }
            return Ok(lut);
        }

        for i in 0..size {
            let linear = i as f64 / denom;
            let mut r = self.r_trc.eval_oetf(linear);
            let mut g = self.g_trc.eval_oetf(linear);
            let mut b = self.b_trc.eval_oetf(linear);

            if let Some(vcgt) = &self.vcgt {
                r = vcgt[0].eval(r);
                g = vcgt[1].eval(g);
                b = vcgt[2].eval(b);
            }

            if let Some((cr, cg, cb)) = client_channels {
                r = sample_u16_lut(cr, r);
                g = sample_u16_lut(cg, g);
                b = sample_u16_lut(cb, b);
            }

            lut.push(DrmColorLut {
                red: unit_to_u16(r),
                green: unit_to_u16(g),
                blue: unit_to_u16(b),
                reserved: 0,
            });
        }

        Ok(lut)
    }
}

/// Converts a floating-point matrix element into Linux DRM S31.32 sign-magnitude format.
pub fn f64_to_drm_s31_32(val: f64) -> u64 {
    const SCALE: f64 = (1u64 << 32) as f64;
    const MAX_MAG: u64 = (1u64 << 63) - 1;
    let mag = (val.abs() * SCALE).round().clamp(0.0, MAX_MAG as f64) as u64;
    if val < 0.0 && mag != 0 {
        mag | (1u64 << 63)
    } else {
        mag
    }
}

/// Standard IEC 61966-2-1 sRGB EOTF (encoded sRGB -> linear light).
pub fn srgb_eotf(u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    if u <= 0.04045 {
        u / 12.92
    } else {
        ((u + 0.055) / 1.055).powf(2.4)
    }
}

fn unit_to_u16(v: f64) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0).round() as u16
}

fn sample_u16_lut(table: &[u16], x: f64) -> f64 {
    if table.is_empty() {
        return x.clamp(0.0, 1.0);
    }
    if table.len() == 1 {
        return table[0] as f64 / 65535.0;
    }
    let pos = x.clamp(0.0, 1.0) * (table.len() - 1) as f64;
    let idx = (pos.floor() as usize).min(table.len() - 2);
    let frac = pos - idx as f64;
    let y0 = table[idx] as f64 / 65535.0;
    let y1 = table[idx + 1] as f64 / 65535.0;
    y0 + (y1 - y0) * frac
}

impl ToneCurve {
    /// Evaluates the inverse of the ICC TRC (i.e. OETF: linear -> encoded).
    fn eval_oetf(&self, linear: f64) -> f64 {
        let y = linear.clamp(0.0, 1.0);
        match self {
            ToneCurve::Identity => y,
            ToneCurve::Gamma(g) => {
                if *g <= 0.0 {
                    y
                } else {
                    y.powf(1.0 / *g)
                }
            }
            ToneCurve::Parametric { func_type, params } => {
                let g = params[0];
                if g <= 0.0 {
                    return y;
                }
                let inv_g = 1.0 / g;
                let a = params[1];
                let b = params[2];
                let c = params[3];
                let d = params[4];
                let e = params[5];
                let f = params[6];

                let x = match func_type {
                    0 => y.powf(inv_g),
                    1 => {
                        if y <= 0.0 {
                            -b / a
                        } else {
                            (y.powf(inv_g) - b) / a
                        }
                    }
                    2 => {
                        if y <= c {
                            -b / a
                        } else {
                            ((y - c).powf(inv_g) - b) / a
                        }
                    }
                    3 => {
                        let y_thresh = c * d;
                        if y < y_thresh {
                            if c > 0.0 {
                                y / c
                            } else {
                                0.0
                            }
                        } else {
                            (y.powf(inv_g) - b) / a
                        }
                    }
                    4 => {
                        let y_thresh = c * d + f;
                        if y < y_thresh {
                            if c > 0.0 {
                                (y - f) / c
                            } else {
                                0.0
                            }
                        } else {
                            ((y - e).max(0.0).powf(inv_g) - b) / a
                        }
                    }
                    _ => y,
                };
                x.clamp(0.0, 1.0)
            }
            ToneCurve::Table(table) => invert_monotonic_table(table, y),
        }
    }
}

/// Inverts a monotonic non-decreasing EOTF table `table[k] = EOTF(k / (N - 1))`.
fn invert_monotonic_table(table: &[f64], y: f64) -> f64 {
    if table.len() < 2 {
        return y.clamp(0.0, 1.0);
    }
    if y <= table[0] {
        return 0.0;
    }
    let last = table.len() - 1;
    if y >= table[last] {
        return 1.0;
    }

    // Binary search for the largest index `lo` with `table[lo] <= y`.
    let mut lo = 0usize;
    let mut hi = last;
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if table[mid] <= y {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    let y0 = table[lo];
    let y1 = table[hi];
    let frac = if y1 > y0 { (y - y0) / (y1 - y0) } else { 0.0 };
    ((lo as f64 + frac) / last as f64).clamp(0.0, 1.0)
}

impl VcgtChannel {
    fn eval(&self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            VcgtChannel::Table(table) => {
                if table.len() < 2 {
                    return table.first().copied().unwrap_or(x);
                }
                let pos = x * (table.len() - 1) as f64;
                let idx = (pos.floor() as usize).min(table.len() - 2);
                let frac = pos - idx as f64;
                (table[idx] + (table[idx + 1] - table[idx]) * frac).clamp(0.0, 1.0)
            }
            VcgtChannel::Formula { gamma, min, max } => {
                (min + (max - min) * x.powf(*gamma)).clamp(0.0, 1.0)
            }
        }
    }
}

fn read_u16_be(data: &[u8], offset: usize) -> anyhow::Result<u16> {
    let bytes: [u8; 2] = data
        .get(offset..offset + 2)
        .context("unexpected EOF reading u16")?
        .try_into()
        .unwrap();
    Ok(u16::from_be_bytes(bytes))
}

fn read_u32_be(data: &[u8], offset: usize) -> anyhow::Result<u32> {
    let bytes: [u8; 4] = data
        .get(offset..offset + 4)
        .context("unexpected EOF reading u32")?
        .try_into()
        .unwrap();
    Ok(u32::from_be_bytes(bytes))
}

fn read_s15fixed16(data: &[u8], offset: usize) -> anyhow::Result<f64> {
    let bytes: [u8; 4] = data
        .get(offset..offset + 4)
        .context("unexpected EOF reading s15Fixed16")?
        .try_into()
        .unwrap();
    Ok(i32::from_be_bytes(bytes) as f64 / 65536.0)
}

fn read_u16fixed16(data: &[u8], offset: usize) -> anyhow::Result<f64> {
    Ok(read_u32_be(data, offset)? as f64 / 65536.0)
}

fn parse_xyz_tag(tag: &[u8]) -> anyhow::Result<DVec3> {
    ensure!(tag.len() >= 20, "XYZ tag too short");
    ensure!(&tag[0..4] == b"XYZ ", "expected XYZ tag type");
    let x = read_s15fixed16(tag, 8)?;
    let y = read_s15fixed16(tag, 12)?;
    let z = read_s15fixed16(tag, 16)?;
    Ok(DVec3::new(x, y, z))
}

fn parse_trc_tag(tag: &[u8]) -> anyhow::Result<ToneCurve> {
    ensure!(tag.len() >= 12, "TRC tag too short");
    match &tag[0..4] {
        b"curv" => {
            let count = read_u32_be(tag, 8)? as usize;
            match count {
                0 => Ok(ToneCurve::Identity),
                1 => {
                    let g = read_u16_be(tag, 12)? as f64 / 256.0;
                    ensure!(g > 0.0, "invalid curv gamma {g}");
                    Ok(ToneCurve::Gamma(g))
                }
                n => {
                    let needed = 12usize
                        .checked_add(n.checked_mul(2).context("curv count overflow")?)
                        .context("curv size overflow")?;
                    ensure!(tag.len() >= needed, "curv tag truncated");
                    let mut table = Vec::with_capacity(n);
                    for i in 0..n {
                        table.push(read_u16_be(tag, 12 + i * 2)? as f64 / 65535.0);
                    }
                    Ok(ToneCurve::Table(table))
                }
            }
        }
        b"para" => {
            let func_type = read_u16_be(tag, 8)?;
            let param_count = match func_type {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 5,
                4 => 7,
                other => bail!("unsupported parametricCurveType function type {other}"),
            };
            let needed = 12 + param_count * 4;
            ensure!(
                tag.len() >= needed,
                "para tag truncated (need {needed}, have {})",
                tag.len()
            );
            let mut params = [0.0f64; 7];
            for (i, slot) in params.iter_mut().enumerate().take(param_count) {
                *slot = read_s15fixed16(tag, 12 + i * 4)?;
            }
            ensure!(params[0] > 0.0, "invalid para gamma {}", params[0]);
            if func_type >= 1 {
                ensure!(params[1].abs() > 1e-12, "invalid para parameter a = 0");
            }
            if func_type == 0 {
                Ok(ToneCurve::Gamma(params[0]))
            } else {
                Ok(ToneCurve::Parametric { func_type, params })
            }
        }
        other => bail!(
            "unsupported TRC tag type {:?}",
            String::from_utf8_lossy(other)
        ),
    }
}

fn parse_vcgt_tag(tag: &[u8]) -> anyhow::Result<[VcgtChannel; 3]> {
    ensure!(tag.len() >= 12, "vcgt tag too short");
    ensure!(&tag[0..4] == b"vcgt", "expected vcgt tag type");
    let gamma_type = read_u32_be(tag, 8)?;
    match gamma_type {
        0 => {
            ensure!(tag.len() >= 18, "vcgt table header too short");
            let channels = read_u16_be(tag, 12)?;
            let entry_count = read_u16_be(tag, 14)? as usize;
            let entry_size = read_u16_be(tag, 16)? as usize;
            ensure!(channels == 3, "vcgt must have 3 channels (got {channels})");
            ensure!(entry_count >= 2, "vcgt table must have >= 2 entries");
            ensure!(
                entry_size == 1 || entry_size == 2,
                "unsupported vcgt entry size {entry_size}"
            );
            let channel_bytes = entry_count
                .checked_mul(entry_size)
                .context("vcgt size overflow")?;
            let total_bytes = 18usize
                .checked_add(channel_bytes.checked_mul(3).context("vcgt size overflow")?)
                .context("vcgt size overflow")?;
            ensure!(tag.len() >= total_bytes, "vcgt table truncated");

            let mut out = Vec::with_capacity(3);
            for ch in 0..3 {
                let base = 18 + ch * channel_bytes;
                let mut table = Vec::with_capacity(entry_count);
                for i in 0..entry_count {
                    let v = if entry_size == 1 {
                        tag[base + i] as f64 / 255.0
                    } else {
                        read_u16_be(tag, base + i * 2)? as f64 / 65535.0
                    };
                    table.push(v);
                }
                out.push(VcgtChannel::Table(table));
            }
            Ok(out.try_into().unwrap())
        }
        1 => {
            ensure!(tag.len() >= 48, "vcgt formula tag too short");
            let mut out = Vec::with_capacity(3);
            for ch in 0..3 {
                let base = 12 + ch * 12;
                let gamma = read_u16fixed16(tag, base)?;
                let min = read_u16fixed16(tag, base + 4)?;
                let max = read_u16fixed16(tag, base + 8)?;
                ensure!(gamma > 0.0, "invalid vcgt formula gamma {gamma}");
                out.push(VcgtChannel::Formula { gamma, min, max });
            }
            Ok(out.try_into().unwrap())
        }
        other => bail!("unsupported vcgt gamma type {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_s15fixed16(buf: &mut Vec<u8>, v: f64) {
        let fixed = (v * 65536.0).round() as i32;
        buf.extend_from_slice(&fixed.to_be_bytes());
    }

    fn make_xyz_tag(v: DVec3) -> Vec<u8> {
        let mut b = Vec::with_capacity(20);
        b.extend_from_slice(b"XYZ ");
        b.extend_from_slice(&0u32.to_be_bytes());
        push_s15fixed16(&mut b, v.x);
        push_s15fixed16(&mut b, v.y);
        push_s15fixed16(&mut b, v.z);
        b
    }

    fn make_para0_tag(gamma: f64) -> Vec<u8> {
        let mut b = Vec::with_capacity(16);
        b.extend_from_slice(b"para");
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u16.to_be_bytes());
        b.extend_from_slice(&0u16.to_be_bytes());
        push_s15fixed16(&mut b, gamma);
        b
    }

    fn make_test_icc(r: DVec3, g: DVec3, b: DVec3, trc: &[u8]) -> Vec<u8> {
        let tags: Vec<([u8; 4], Vec<u8>)> = vec![
            (*b"rXYZ", make_xyz_tag(r)),
            (*b"gXYZ", make_xyz_tag(g)),
            (*b"bXYZ", make_xyz_tag(b)),
            (*b"rTRC", trc.to_vec()),
            (*b"gTRC", trc.to_vec()),
            (*b"bTRC", trc.to_vec()),
        ];

        let mut header = vec![0u8; 128];
        header[16..20].copy_from_slice(b"RGB ");
        header[20..24].copy_from_slice(b"XYZ ");
        header[36..40].copy_from_slice(b"acsp");

        let mut data = header;
        data.extend_from_slice(&(tags.len() as u32).to_be_bytes());

        let mut offset = 132 + tags.len() * 12;
        for (sig, payload) in &tags {
            data.extend_from_slice(sig);
            data.extend_from_slice(&(offset as u32).to_be_bytes());
            data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            offset += payload.len();
        }
        for (_, payload) in &tags {
            data.extend_from_slice(payload);
        }
        let total = data.len() as u32;
        data[0..4].copy_from_slice(&total.to_be_bytes());
        data
    }

    #[test]
    fn drm_s31_32_encoding() {
        assert_eq!(f64_to_drm_s31_32(0.0), 0);
        assert_eq!(f64_to_drm_s31_32(-0.0), 0);
        assert_eq!(f64_to_drm_s31_32(1.0), 1u64 << 32);
        assert_eq!(f64_to_drm_s31_32(0.5), 1u64 << 31);
        assert_eq!(f64_to_drm_s31_32(-1.0), (1u64 << 63) | (1u64 << 32));
        assert_eq!(f64_to_drm_s31_32(-0.25), (1u64 << 63) | (1u64 << 30));
    }

    #[test]
    fn srgb_identity_icc_produces_identity_ctm() {
        let icc_bytes = make_test_icc(
            M_SRGB_D50.col(0),
            M_SRGB_D50.col(1),
            M_SRGB_D50.col(2),
            &make_para0_tag(2.2),
        );
        let icc = IccProfile::from_bytes(&icc_bytes).unwrap();
        let ctm = icc.ctm();
        let expected = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        for (a, b) in ctm.iter().zip(expected.iter()) {
            assert!((a - b).abs() < 1e-4, "ctm mismatch: {ctm:?}");
        }
    }

    #[test]
    fn dci_p3_icc_preserves_white_and_clamps_red() {
        let icc_bytes = make_test_icc(
            DVec3::new(0.51698303, 0.24244690, -0.00103760),
            DVec3::new(0.28974915, 0.69161987, 0.04183960),
            DVec3::new(0.15747070, 0.06593323, 0.78410339),
            &make_para0_tag(2.2),
        );
        let icc = IccProfile::from_bytes(&icc_bytes).unwrap();
        let ctm = icc.ctm();

        // White (1, 1, 1) must map to (1, 1, 1) (Relative Colorimetric).
        for row in 0..3 {
            let sum = ctm[row * 3] + ctm[row * 3 + 1] + ctm[row * 3 + 2];
            assert!((sum - 1.0).abs() < 1e-4, "row {row} sum = {sum}");
        }

        // Pure sRGB red (1, 0, 0) maps inside DCI-P3 (~0.820, ~0.033, ~0.017).
        assert!((ctm[0] - 0.820).abs() < 0.002);
        assert!((ctm[3] - 0.033).abs() < 0.002);
        assert!((ctm[6] - 0.017).abs() < 0.002);
    }

    #[test]
    fn gamma_lut_composes_with_client_ramp() {
        let icc_bytes = make_test_icc(
            M_SRGB_D50.col(0),
            M_SRGB_D50.col(1),
            M_SRGB_D50.col(2),
            &make_para0_tag(2.2),
        );
        let icc = IccProfile::from_bytes(&icc_bytes).unwrap();

        let n = 256usize;
        let base = icc.build_gamma_lut(n, None).unwrap();

        // Identity client ramp should match base LUT.
        let mut id_ramp = Vec::with_capacity(n * 3);
        for _ in 0..3 {
            for i in 0..n {
                id_ramp.push(((i as f64 / (n - 1) as f64) * 65535.0).round() as u16);
            }
        }
        let composed_id = icc.build_gamma_lut(n, Some(&id_ramp)).unwrap();
        for (a, b) in base.iter().zip(composed_id.iter()) {
            assert!((a.red as i32 - b.red as i32).abs() <= 1);
            assert!((a.green as i32 - b.green as i32).abs() <= 1);
            assert!((a.blue as i32 - b.blue as i32).abs() <= 1);
        }

        // Warm client ramp (blue scaled by 0.5).
        let mut warm_ramp = id_ramp.clone();
        for b_val in &mut warm_ramp[2 * n..3 * n] {
            *b_val /= 2;
        }
        let composed_warm = icc.build_gamma_lut(n, Some(&warm_ramp)).unwrap();
        assert_eq!(composed_warm[n - 1].red, 65535);
        assert!((composed_warm[n - 1].blue as i32 - 32768).abs() <= 2);
    }

    #[test]
    fn parametric_srgb_trc_inverts_accurately() {
        // sRGB para type 3: g=2.4, a=1/1.055, b=0.055/1.055, c=1/12.92, d=0.04045
        let curve = ToneCurve::Parametric {
            func_type: 3,
            params: [
                2.4,
                1.0 / 1.055,
                0.055 / 1.055,
                1.0 / 12.92,
                0.04045,
                0.0,
                0.0,
            ],
        };
        for i in 0..=100 {
            let u = i as f64 / 100.0;
            let linear = srgb_eotf(u);
            let recovered = curve.eval_oetf(linear);
            assert!(
                (recovered - u).abs() < 1e-6,
                "u={u}, linear={linear}, recovered={recovered}"
            );
        }
    }

    #[test]
    fn curv_table_inversion_is_monotonic_and_accurate() {
        let table: Vec<f64> = (0..=256).map(|i| (i as f64 / 256.0).powf(2.2)).collect();
        let curve = ToneCurve::Table(table);
        let mut prev = -1.0;
        for i in 0..=100 {
            let linear = i as f64 / 100.0;
            let u = curve.eval_oetf(linear);
            assert!(u >= prev);
            prev = u;
            let expected = linear.powf(1.0 / 2.2);
            assert!(
                (u - expected).abs() < 2e-3,
                "linear={linear}, u={u}, expected={expected}"
            );
        }
    }
}
