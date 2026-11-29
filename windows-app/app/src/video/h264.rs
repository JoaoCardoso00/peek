//! Leitura mínima de H.264 no formato Annex B.

/// Tipos das unidades NAL, na ordem em que aparecem.
pub fn nal_types(data: &[u8]) -> impl Iterator<Item = u8> {
    data.windows(4).filter(|w| w[..3] == [0, 0, 1]).map(|w| w[3] & 0x1f)
}

pub fn is_keyframe(data: &[u8]) -> bool {
    nal_types(data).any(|t| t == 5)
}

/// SPS: parâmetros que o decodificador precisa antes de um quadro completo.
pub fn has_parameter_sets(data: &[u8]) -> bool {
    nal_types(data).any(|t| t == 7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_nal_units_with_both_start_codes() {
        let key = [0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3];
        assert_eq!(nal_types(&key).collect::<Vec<_>>(), [7, 8, 5]);
        assert!(is_keyframe(&key) && has_parameter_sets(&key));
        let delta = [0, 0, 0, 1, 0x41, 9];
        assert!(!is_keyframe(&delta) && !has_parameter_sets(&delta));
    }
}
