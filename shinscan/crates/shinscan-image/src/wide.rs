//! Compiles hot loops twice, for any x86-64 and for AVX2, and picks one at run time.
//!
//! Both copies come from the same source and neither uses fused multiply-add, so they give the
//! same bits; only the vector width differs.

/// `wide! { fn name(a: A, b: B) -> R { body } }`
macro_rules! wide {
    ($(#[$m:meta])* $vis:vis fn $name:ident $(<$(const $c:ident: $ct:ty),+>)? ($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])*
        #[allow(clippy::too_many_arguments)]
        $vis fn $name $(<$(const $c: $ct),+>)? ($($a: $t),*) $(-> $r)? {
            #[inline(always)]
            #[allow(clippy::too_many_arguments)]
            fn body $(<$(const $c: $ct),+>)? ($($a: $t),*) $(-> $r)? $body
            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt,popcnt")]
                #[allow(clippy::too_many_arguments)]
                fn avx2 $(<$(const $c: $ct),+>)? ($($a: $t),*) $(-> $r)? {
                    body $(::<$($c),+>)? ($($a),*)
                }
                if $crate::wide::avx2() {
                    // SAFETY: the processor has just been seen to support these features.
                    return unsafe { avx2 $(::<$($c),+>)? ($($a),*) };
                }
            }
            body $(::<$($c),+>)? ($($a),*)
        }
    };
}
pub(crate) use wide;

#[cfg(target_arch = "x86_64")]
#[inline]
pub(crate) fn avx2() -> bool {
    is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("bmi1")
        && is_x86_feature_detected!("bmi2")
        && is_x86_feature_detected!("lzcnt")
        && is_x86_feature_detected!("popcnt")
}

/// `v.round().clamp(0.0, 65535.0) as u16`, in a form that compiles to whole vectors.
#[inline(always)]
pub(crate) fn to_u16(v: f32) -> u16 {
    // The largest number below a half: with a half itself, 0.49999997 would round up.
    const HALF: f32 = 0.5 - f32::EPSILON / 4.0;
    let v = v.max(0.0).min(65535.0);
    // SAFETY: `max` turned NaN into 0, and what is left fits.
    unsafe { (v + HALF).to_int_unchecked::<i32>() as u16 }
}

#[cfg(test)]
mod tests {
    use super::to_u16;

    #[test]
    fn rounds_as_the_standard_library_does() {
        let plain = |v: f32| v.round().clamp(0.0, 65535.0) as u16;
        for n in 0..=65535u32 {
            for near in [n as f32, n as f32 + 0.5] {
                for step in -3i32..=3 {
                    let v = f32::from_bits((near.to_bits() as i32).saturating_add(step).max(0) as u32);
                    assert_eq!(to_u16(v), plain(v), "{v}");
                    assert_eq!(to_u16(-v), 0);
                }
            }
        }
        for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, 65535.4, 65535.5, 65536.0] {
            assert_eq!(to_u16(v), plain(v), "{v}");
        }
    }
}
