const NAL_IDR: u8 = 5;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;
const START_CODE: [u8; 4] = [0, 0, 0, 1];

pub fn units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut ranges = Vec::with_capacity(starts.len());
    for (index, &start) in starts.iter().enumerate() {
        let mut end = starts
            .get(index + 1)
            .map(|next| next - 3)
            .unwrap_or(data.len());
        // Trailing zeros belong to the next 4-byte start code.
        while end > start && data[end - 1] == 0 && index + 1 < starts.len() {
            end -= 1;
        }
        ranges.push(start..end);
    }
    ranges
        .into_iter()
        .map(move |range| &data[range])
        .filter(|unit| !unit.is_empty())
}

pub fn unit_type(unit: &[u8]) -> u8 {
    unit.first().map(|byte| byte & 0x1f).unwrap_or(0)
}

pub fn is_keyframe(access_unit: &[u8]) -> bool {
    units(access_unit).any(|unit| unit_type(unit) == NAL_IDR)
}

pub fn has_parameter_sets(access_unit: &[u8]) -> bool {
    units(access_unit).any(|unit| unit_type(unit) == NAL_SPS)
}

pub fn parameter_sets(access_unit: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut has_sps = false;
    let mut has_pps = false;
    for unit in units(access_unit) {
        match unit_type(unit) {
            NAL_SPS => has_sps = true,
            NAL_PPS => has_pps = true,
            _ => continue,
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(unit);
    }
    (has_sps && has_pps).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AU: &[u8] = &[
        0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, // SPS
        0, 0, 1, 0x68, 0xce, // PPS (3-byte start code)
        0, 0, 0, 1, 0x65, 0x88, 0x00, 0x10, // IDR slice ending in 0x00, 0x10
    ];

    #[test]
    fn splits_units() {
        let types: Vec<u8> = units(AU).map(unit_type).collect();
        assert_eq!(types, vec![7, 8, 5]);
        let idr = units(AU).last().unwrap();
        assert_eq!(idr, &[0x65, 0x88, 0x00, 0x10]);
    }

    #[test]
    fn detects_keyframes_and_parameter_sets() {
        assert!(is_keyframe(AU));
        assert!(has_parameter_sets(AU));
        assert_eq!(
            parameter_sets(AU).unwrap(),
            vec![0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, 0, 0, 0, 1, 0x68, 0xce]
        );
        let p_frame = [0, 0, 0, 1, 0x41, 0x9a];
        assert!(!is_keyframe(&p_frame));
        assert!(parameter_sets(&p_frame).is_none());
    }
}
