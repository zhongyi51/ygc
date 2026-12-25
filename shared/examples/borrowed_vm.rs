//! Stack evaluation and explicit capture for an escaping closure.
//! Run with cargo run --example borrowed_vm
use ygc_shared::OnceLock;
use ygc_shared::{force_collect, stats, Gc, Trace};

#[derive(Clone, Copy, Trace)]
struct Values {
    x: u32,
    y: u32,
}

// Both stack bindings and heap bindings use this same evaluator.
struct Call<'a> {
    local: &'a Values,
    outer: &'a Values,
}

impl Call<'_> {
    fn eval(&self, arg: u32) -> u32 {
        let left = self.local.x + self.outer.x;
        let right = self.local.y ^ self.outer.y;
        left.wrapping_mul(arg).wrapping_add(right)
    }

    // A closure that escapes keeps a copy of the captured values and a
    // reference to its enclosing scope, which in turn names the closure.
    fn capture(&self) -> Gc<Closure> {
        let closure = Gc::new(Closure {
            bindings: *self.local,
            scope: Gc::new(Scope {
                bindings: *self.outer,
                function: OnceLock::new(),
            }),
        });
        assert!(closure.scope.function.set(closure.clone()).is_ok());
        closure
    }
}

#[derive(Trace)]
struct Scope {
    bindings: Values,
    function: OnceLock<Gc<Closure>>,
}
#[derive(Trace)]
struct Closure {
    bindings: Values,
    scope: Gc<Scope>,
}

impl Closure {
    fn call(&self) -> Call<'_> {
        Call {
            local: &self.bindings,
            outer: &self.scope.bindings,
        }
    }
}

fn main() {
    let outer = Values { x: 17, y: 31 };
    let mut saved = Vec::new();
    for arg in 0..4096 {
        let local = Values { x: arg, y: !arg };
        let call = Call {
            local: &local,
            outer: &outer,
        };
        let answer = call.eval(arg);
        if arg % 16 == 0 {
            saved.push((arg, call.capture(), answer));
        }
        std::hint::black_box(answer);
    }
    force_collect();
    let keep = saved.len() * 2;
    assert_eq!(stats().live, keep);
    for (arg, closure, answer) in &saved {
        let named = closure.scope.function.get().unwrap();
        assert!(Gc::ptr_eq(named, closure));
        assert_eq!(named.call().eval(*arg), *answer);
    }
    drop(saved);
    force_collect();
    let s = stats();
    assert_eq!(
        (s.live, s.allocated, s.reclaimed),
        (0, keep as u64, keep as u64)
    );
    println!(
        "4096 calls, {} saved closures, {} reclaimed nodes",
        keep / 2,
        s.reclaimed
    );
}
