//! Loops built twice on x86-64: for every processor, and for those with AVX2 (most since 2013).

/// `f()`, with the instructions this processor has. The compiler makes no other use of them than to
/// do more of the same at once, so the result does not depend on it. Only what is inlined into `f`
/// gains: a closure should be `#[inline(always)]`, and so should the function it calls.
#[inline(always)]
pub(crate) fn wide<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    return pulp::Arch::new().dispatch(f);
    #[cfg(not(target_arch = "x86_64"))]
    f()
}
