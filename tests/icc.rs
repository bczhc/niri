use std::path::Path;

use glam::DVec3;
use niri::utils::icc::{f64_to_drm_s31_32, srgb_eotf, IccProfile};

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

fn make_para3_srgb_tag() -> Vec<u8> {
    let mut b = Vec::with_capacity(32);
    b.extend_from_slice(b"para");
    b.extend_from_slice(&0u32.to_be_bytes());
    b.extend_from_slice(&3u16.to_be_bytes());
    b.extend_from_slice(&0u16.to_be_bytes());
    for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
        push_s15fixed16(&mut b, v);
    }
    b
}

fn make_curv_table_tag(gamma: f64, n: usize) -> Vec<u8> {
    let mut b = Vec::with_capacity(12 + n * 2);
    b.extend_from_slice(b"curv");
    b.extend_from_slice(&0u32.to_be_bytes());
    b.extend_from_slice(&(n as u32).to_be_bytes());
    for i in 0..n {
        let u = i as f64 / (n - 1) as f64;
        let y = (u.powf(gamma) * 65535.0).round() as u16;
        b.extend_from_slice(&y.to_be_bytes());
    }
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
fn drm_s31_32_sign_magnitude_encoding() {
    assert_eq!(f64_to_drm_s31_32(0.0), 0);
    assert_eq!(f64_to_drm_s31_32(-0.0), 0);
    assert_eq!(f64_to_drm_s31_32(1.0), 1u64 << 32);
    assert_eq!(f64_to_drm_s31_32(0.5), 1u64 << 31);
    assert_eq!(f64_to_drm_s31_32(-1.0), (1u64 << 63) | (1u64 << 32));
    assert_eq!(
        f64_to_drm_s31_32(-0.0014),
        (1u64 << 63) | ((0.0014 * (1u64 << 32) as f64).round() as u64)
    );
}

#[test]
fn dci_p3_relative_colorimetric_pipeline() {
    let icc_bytes = make_test_icc(
        DVec3::new(0.51698303, 0.24244690, -0.00103760),
        DVec3::new(0.28974915, 0.69161987, 0.04183960),
        DVec3::new(0.15747070, 0.06593323, 0.78410339),
        &make_para0_tag(2.2),
    );
    let icc = IccProfile::from_bytes(&icc_bytes).unwrap();
    let ctm = icc.ctm();

    // White (1, 1, 1) must stay (1, 1, 1).
    for row in 0..3 {
        let sum = ctm[row * 3] + ctm[row * 3 + 1] + ctm[row * 3 + 2];
        assert!((sum - 1.0).abs() < 1e-4, "row {row} sum = {sum}");
    }

    // Pure sRGB red -> clamped inside DCI-P3.
    assert!((ctm[0] - 0.820).abs() < 0.002);
    assert!((ctm[3] - 0.033).abs() < 0.002);
    assert!((ctm[6] - 0.017).abs() < 0.002);

    // Check Intel TigerLake sizes: degamma = 33, gamma = 262145.
    let degamma = icc.build_degamma_lut(33);
    assert_eq!(degamma.len(), 33);
    assert_eq!(degamma[0].red, 0);
    assert_eq!(degamma[32].red, 65535);
    assert!(degamma.windows(2).all(|w| w[0].red <= w[1].red));

    let gamma = icc.build_gamma_lut(262145, None).unwrap();
    assert_eq!(gamma.len(), 262145);
    assert_eq!(gamma[0].red, 0);
    assert_eq!(gamma[262144].red, 65535);
    assert!(gamma.windows(2).all(|w| w[0].red <= w[1].red));
}

#[test]
fn srgb_para3_round_trip() {
    let icc_bytes = make_test_icc(
        DVec3::new(0.43604204, 0.22248482, 0.01392028),
        DVec3::new(0.38511413, 0.71690455, 0.09706760),
        DVec3::new(0.14304671, 0.06061063, 0.71391751),
        &make_para3_srgb_tag(),
    );
    let icc = IccProfile::from_bytes(&icc_bytes).unwrap();
    let gamma = icc.build_gamma_lut(1025, None).unwrap();

    // Check that sRGB EOTF followed by linearly interpolated gamma LUT recovers input accurately.
    for step in [0.0f64, 0.02, 0.04, 0.1, 0.5, 0.9, 1.0] {
        let lin = srgb_eotf(step);
        let pos = lin * 1024.0;
        let idx = (pos.floor() as usize).min(1023);
        let frac = pos - idx as f64;
        let y0 = gamma[idx].red as f64 / 65535.0;
        let y1 = gamma[idx + 1].red as f64 / 65535.0;
        let out = y0 + (y1 - y0) * frac;
        assert!(
            (out - step).abs() < 2e-3,
            "step={step}, lin={lin}, out={out}"
        );
    }
}

#[test]
fn curv_table_and_client_gamma_composition() {
    let icc_bytes = make_test_icc(
        DVec3::new(0.43604204, 0.22248482, 0.01392028),
        DVec3::new(0.38511413, 0.71690455, 0.09706760),
        DVec3::new(0.14304671, 0.06061063, 0.71391751),
        &make_curv_table_tag(2.2, 256),
    );
    let icc = IccProfile::from_bytes(&icc_bytes).unwrap();

    let n = 256usize;
    let base = icc.build_gamma_lut(n, None).unwrap();
    assert!(base.windows(2).all(|w| w[0].red <= w[1].red));

    // Warm client ramp: blue at 50%.
    let mut ramp = Vec::with_capacity(n * 3);
    for ch in 0..3 {
        for i in 0..n {
            let mut v = ((i as f64 / (n - 1) as f64) * 65535.0).round() as u16;
            if ch == 2 {
                v /= 2;
            }
            ramp.push(v);
        }
    }
    let composed = icc.build_gamma_lut(n, Some(&ramp)).unwrap();
    assert_eq!(composed[n - 1].red, 65535);
    assert_eq!(composed[n - 1].green, 65535);
    assert!((composed[n - 1].blue as i32 - 32768).abs() <= 2);
}

#[test]
fn parse_local_edid_icc_if_present() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let p = Path::new(&home).join(".local/share/icc/edid-962f3b801915af201581d0237eca16f6.icc");
    if !p.exists() {
        return;
    }
    let icc = IccProfile::from_file(&p).unwrap();
    let ctm = icc.ctm();
    for row in 0..3 {
        let sum = ctm[row * 3] + ctm[row * 3 + 1] + ctm[row * 3 + 2];
        assert!((sum - 1.0).abs() < 1e-4, "row {row} sum = {sum}");
    }
    let drm_ctm = icc.drm_ctm();
    // Row 0 col 2 is small negative (-0.0014), so sign bit (bit 63) must be set.
    assert_ne!(drm_ctm.matrix[2] & (1u64 << 63), 0);
    // Diagonal entries are positive, sign bit must be 0.
    assert_eq!(drm_ctm.matrix[0] & (1u64 << 63), 0);
    assert_eq!(drm_ctm.matrix[4] & (1u64 << 63), 0);
    assert_eq!(drm_ctm.matrix[8] & (1u64 << 63), 0);
}
