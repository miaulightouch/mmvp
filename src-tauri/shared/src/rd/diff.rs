//! The rebuilt `Rd` against the old one (`unity_oracle_v0::rd`, mmvp commit 5d4a4d7, docs/spec/unity.md): the same value,
//! error text and position after every step of a generated sequence of reads, either endianness. Fixed seed in a pull
//! request's run; the daily run explores (testkit::explore).
use super::Rd;
use crate::testkit::explore;
use crate::unity_oracle_v0::rd as old;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;

fn config() -> ProptestConfig {
    let (cases, seed) = explore(3000, 0x7264_7264, 100_000);
    ProptestConfig {
        cases,
        max_shrink_iters: 2000,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..ProptestConfig::default()
    }
}

#[derive(Debug, Clone, Copy)]
enum Op {
    U8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    Cstr,
    Align(usize),
    Take(usize),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        1 => Just(Op::U8),
        1 => Just(Op::U16),
        1 => Just(Op::I16),
        1 => Just(Op::U32),
        1 => Just(Op::I32),
        1 => Just(Op::U64),
        1 => Just(Op::I64),
        3 => Just(Op::Cstr),
        2 => (1usize..20).prop_map(Op::Align),
        2 => prop_oneof![0usize..40, Just(usize::MAX / 4)].prop_map(Op::Take),
    ]
}

/// What each op gives, as text, and the position after it. `Cstr` after the position passed the end is not run: the old code
/// panics there (out of scope, #31).
macro_rules! run {
    ($rd:ty, $buf:expr, $be:expr, $ops:expr) => {{
        let mut r = <$rd>::new($buf, $be);
        let mut out = Vec::new();
        for op in $ops {
            let v = match *op {
                Op::U8 => r.u8().map(|v| format!("{v}")),
                Op::U16 => r.u16().map(|v| format!("{v}")),
                Op::I16 => r.i16().map(|v| format!("{v}")),
                Op::U32 => r.u32().map(|v| format!("{v}")),
                Op::I32 => r.i32().map(|v| format!("{v}")),
                Op::U64 => r.u64().map(|v| format!("{v}")),
                Op::I64 => r.i64().map(|v| format!("{v}")),
                Op::Cstr if r.pos > r.buf.len() => Ok("skipped".to_string()),
                Op::Cstr => r.cstr(),
                Op::Align(n) => {
                    r.align(n);
                    Ok(String::new())
                }
                Op::Take(n) => r.take(n).map(|b| format!("{b:?}")),
            };
            out.push((v.map_err(|e| format!("{e}")), r.pos, r.be));
        }
        out
    }};
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn reading_says_what_the_old_one_said(
        buf in prop_oneof![
            proptest::collection::vec(any::<u8>(), 0..48),
            proptest::collection::vec(prop_oneof![Just(0u8), Just(b'a'), Just(0xFF), Just(0xC3), any::<u8>()], 0..48),
        ],
        be in any::<bool>(),
        ops in proptest::collection::vec(op(), 0..14),
    ) {
        prop_assert_eq!(run!(Rd, &buf, be, &ops), run!(old::Rd, &buf, be, &ops), "{:?} {:?}", buf, ops);
    }
}
