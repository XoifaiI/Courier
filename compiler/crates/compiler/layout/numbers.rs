//! Bit widths and quantization steps.

use super::types::MAX_LEAF_BITS;

/// The bits that hold every number in `0..=max`; at least one.
pub fn bits_for(max: u64) -> u32 {
    (64 - max.leading_zeros()).max(1)
}

/// How many `step`s span `min..max`, rounded up. The 1e-9 keeps a range of whole steps, whose
/// quotient can land just above a whole number, from gaining a step.
pub fn float_steps(min: f64, max: f64, step: f64) -> u64 {
    ((max - min) / step - 1e-9).ceil() as u64
}

/// The fewest bits whose `2^bits - 2` steps keep the error within `degrees`, taking a step's
/// error to be at most `3√2 / steps` radians (derived at `unit_steps`).
fn step_bits(degrees: f64) -> u32 {
    let needed = (3.0 * std::f64::consts::SQRT_2 / degrees.to_radians()).ceil() as u64;
    bits_for(needed + 1)
}

/// How many steps each of a rotation's three sent quaternion components is split into, for
/// an error of at most `degrees`: `2^bits - 2`, for 4 to 16 bits.
pub fn rotation_steps(degrees: f64) -> u32 {
    let bits = step_bits(degrees).clamp(4, 16);
    (1 << bits) - 2
}

/// How many steps each of a unit vector's two octahedral coordinates is split into, for an
/// error of at most `degrees`: `2^bits - 2`. The count is even so that the middle step is 0 and
/// the axes are sent exactly. Rounding moves each coordinate at most a step's half, `1 / steps` of its
/// range of 2, and turning the coordinates back into a direction stretches a move by at most
/// 3 (on the cube's diagonals), so the error is at most `3√2 / steps` radians.
pub fn unit_steps(degrees: f64) -> u32 {
    (1 << step_bits(degrees)) - 2
}

/// The low `bits` bits set. A width of `MAX_LEAF_BITS` or more gives `MAX_LEAF_BITS` bits.
pub fn mask(bits: u32) -> u64 {
    if bits >= MAX_LEAF_BITS { (1 << MAX_LEAF_BITS) - 1 } else { (1 << bits) - 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_cover_their_maximum() {
        assert_eq!(bits_for(0), 1);
        assert_eq!(bits_for(1), 1);
        assert_eq!(bits_for(255), 8);
        assert_eq!(bits_for(256), 9);
        assert_eq!(bits_for(u64::from(u32::MAX)), 32);
    }

    #[test]
    fn whole_step_ranges_gain_no_step() {
        assert_eq!(float_steps(-100.0, 100.0, 0.01), 20000);
        assert_eq!(float_steps(0.0, 1.0, 0.3), 4);
    }

    #[test]
    fn rotation_steps_are_even_and_tighten_with_precision() {
        for degrees in [45.0, 2.0, 0.5, 0.25, 0.001] {
            assert_eq!(rotation_steps(degrees) % 2, 0);
        }
        assert!(rotation_steps(0.25) > rotation_steps(0.5));
    }

    #[test]
    fn unit_steps_are_even_and_keep_the_error_within_the_degrees() {
        for degrees in [45.0, 10.0, 2.0, 0.25, 0.1, 0.001] {
            let steps = unit_steps(degrees);
            assert_eq!(steps % 2, 0, "{degrees}");
            assert!(3.0 * std::f64::consts::SQRT_2 / f64::from(steps) <= degrees.to_radians(), "{degrees}");
            // One bit fewer would not do.
            let fewer = (steps + 2) / 2 - 2;
            assert!(3.0 * std::f64::consts::SQRT_2 / f64::from(fewer) > degrees.to_radians(), "{degrees}");
        }
        assert_eq!(unit_steps(0.25), 1022);
    }
}
