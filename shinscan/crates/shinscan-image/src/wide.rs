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
