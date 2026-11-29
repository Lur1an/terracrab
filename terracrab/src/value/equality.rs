use bigdecimal::BigDecimal;
use rmpv::Value as Msgpack;

use super::{Type, dynamic};

/// Terraform orders object keys and set elements canonically. Numbers within them
/// can still have different wire representations on the two sides of a plan.
pub(crate) fn equivalent(left: &Msgpack, right: &Msgpack, ty: &Type) -> bool {
    compare(left, right, ty, false)
}

/// During apply, planned unknowns can resolve to any value. Known values still
/// compare by Terraform type, including set order and numeric representation.
pub(super) fn agrees_with_plan(planned: &Msgpack, actual: &Msgpack, ty: &Type) -> bool {
    compare(planned, actual, ty, true)
}

fn compare(left: &Msgpack, right: &Msgpack, ty: &Type, resolving_unknowns: bool) -> bool {
    if left == right || (resolving_unknowns && matches!(left, Msgpack::Ext(..))) {
        return true;
    }
    let matches = |a: &Msgpack, b: &Msgpack, ty: &Type| compare(a, b, ty, resolving_unknowns);
    match (ty, left, right) {
        // Refinements are retained on the wire, but framework unknown values
        // of the same type compare equal regardless of their refinement bytes.
        (_, Msgpack::Ext(..), Msgpack::Ext(..)) => true,
        (Type::Number, _, _) => decimal(left)
            .zip(decimal(right))
            .is_some_and(|(a, b)| a == b),
        (Type::Set(element), Msgpack::Array(a), Msgpack::Array(b)) => {
            if resolving_unknowns && a.iter().any(|v| !super::is_wholly_known(v)) {
                // Once known, multiple planned members can collapse to one set element.
                resolved_set(a, b, |p, v| matches(p, v, element))
            } else {
                same_members(a, b, |a, b| matches(a, b, element))
            }
        }
        (Type::List(element), Msgpack::Array(a), Msgpack::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| matches(a, b, element))
        }
        (Type::Tuple(types), Msgpack::Array(a), Msgpack::Array(b)) => {
            a.len() == types.len()
                && b.len() == types.len()
                && a.iter()
                    .zip(b)
                    .zip(types)
                    .all(|((a, b), ty)| matches(a, b, ty))
        }
        (_, Msgpack::Map(a), Msgpack::Map(b)) => same_members(a, b, |(ka, a), (kb, b)| {
            let element = match ty {
                Type::Map(element) => Some(element.as_ref()),
                Type::Object(fields) => ka.as_str().and_then(|key| fields.get(key)),
                _ => None,
            };
            ka == kb && element.is_some_and(|ty| matches(a, b, ty))
        }),
        (Type::Dynamic, Msgpack::Array(_), Msgpack::Array(_)) => {
            match (dynamic::split_wire(left), dynamic::split_wire(right)) {
                (Ok((ta, a)), Ok((tb, b))) => ta == tb && matches(a, b, &ta),
                _ => false,
            }
        }
        _ => false,
    }
}

/// Each planned member must have a possible result, and each distinct result
/// needs a distinct planned member. A greedy match can spend an unknown on a
/// result that was already known, leaving no match for another result.
fn resolved_set(
    planned: &[Msgpack],
    actual: &[Msgpack],
    matches: impl Fn(&Msgpack, &Msgpack) -> bool,
) -> bool {
    if actual.len() > planned.len() {
        return false;
    }
    let mut candidates = vec![Vec::new(); actual.len()];
    for (p, member) in planned.iter().enumerate() {
        let mut found = false;
        for (a, value) in actual.iter().enumerate() {
            if matches(member, value) {
                candidates[a].push(p);
                found = true;
            }
        }
        if !found {
            return false;
        }
    }

    fn assign(
        actual: usize,
        candidates: &[Vec<usize>],
        assigned: &mut [Option<usize>],
        visited: &mut [bool],
    ) -> bool {
        for &p in &candidates[actual] {
            if visited[p] {
                continue;
            }
            visited[p] = true;
            if assigned[p].is_none_or(|other| assign(other, candidates, assigned, visited)) {
                assigned[p] = Some(actual);
                return true;
            }
        }
        false
    }
    let mut assigned = vec![None; planned.len()];
    (0..actual.len()).all(|a| {
        assign(
            a,
            &candidates,
            &mut assigned,
            &mut vec![false; planned.len()],
        )
    })
}

pub(crate) fn same_members<T>(a: &[T], b: &[T], equal: impl Fn(&T, &T) -> bool) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if a.iter().zip(b).all(|(a, b)| equal(a, b)) {
        return true;
    }
    // Match one-to-one: a known set may contain several not-yet-known elements.
    let mut remaining: Vec<_> = b.iter().collect();
    for item in a {
        let Some(index) = remaining.iter().position(|other| equal(item, other)) else {
            return false;
        };
        remaining.swap_remove(index);
    }
    true
}

fn decimal(raw: &Msgpack) -> Option<BigDecimal> {
    match raw {
        Msgpack::Integer(i) => i
            .as_i64()
            .map(BigDecimal::from)
            .or_else(|| i.as_u64().map(BigDecimal::from)),
        Msgpack::String(s) => s.as_str()?.parse().ok(),
        Msgpack::F32(f) => float_decimal(f64::from(*f)),
        Msgpack::F64(f) => float_decimal(*f),
        _ => None,
    }
}

fn float_decimal(value: f64) -> Option<BigDecimal> {
    // cty compares integral floats as exact integers. For fractions it uses the
    // shortest decimal spelling at the float's precision (so 0.1 equals "0.1").
    if value.fract() == 0.0 {
        BigDecimal::try_from(value).ok()
    } else {
        format!("{value:?}").parse().ok()
    }
}
