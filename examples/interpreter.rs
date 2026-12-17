//! A tiny bytecode interpreter with mutually recursive lexical closures.
//! Program text and call stacks belong to Rust. Only escaping environments
//! and function objects participate in the GC graph.
use std::collections::BTreeMap;
use ygc::{Gc, GcCell, Trace};

#[derive(Trace, Default)]
struct Scope {
    functions: GcCell<BTreeMap<&'static str, Gc<Closure>>>,
}

#[derive(Trace)]
struct Closure {
    entry: usize,
    captured: Gc<Scope>,
}

enum Op {
    Argument,
    IfZeroReturn(i64),
    SubtractOne,
    Call(&'static str),
    Return,
}

struct Interpreter<'a> {
    code: &'a [Op],
    stress_gc: bool,
}

impl Interpreter<'_> {
    fn call(&self, scope: &Scope, name: &str, arg: i64) -> i64 {
        // No Gc clone for a temporary lookup. A shared guard and &Closure
        // remain valid across recursion and even an intervening collection.
        let bindings = scope.functions.borrow();
        let function: &Closure = &bindings[name];
        if self.stress_gc {
            ygc::force_collect();
        }
        let mut acc = 0;
        for op in &self.code[function.entry..] {
            match *op {
                Op::Argument => acc = arg,
                Op::IfZeroReturn(value) if acc == 0 => return value,
                Op::IfZeroReturn(_) => {}
                Op::SubtractOne => acc -= 1,
                Op::Call(callee) => acc = self.call(&function.captured, callee, acc),
                Op::Return => return acc,
            }
        }
        panic!("missing return instruction")
    }
}

fn program(stress_gc: bool) -> i64 {
    use Op::*;
    let code = [
        Argument,
        IfZeroReturn(1),
        SubtractOne,
        Call("odd"),
        Return,
        Argument,
        IfZeroReturn(0),
        SubtractOne,
        Call("even"),
        Return,
    ];
    let vm = Interpreter {
        code: &code,
        stress_gc,
    };
    let root = Gc::new(Scope::default());
    {
        let mut names = root.functions.borrow_mut();
        for (name, entry) in [("even", 0), ("odd", 5)] {
            // This edge escapes the current call and needs shared ownership.
            names.insert(
                name,
                Gc::new(Closure {
                    entry,
                    captured: root.clone(),
                }),
            );
        }
    }
    vm.call(&root, "even", 42)
}

fn main() {
    println!("even(42) = {}", program(false));
    // The scope and its closures now form an unreachable cycle.
    ygc::force_collect();
}

#[test]
fn borrowed_closures_survive_a_collection_in_each_call() {
    assert_eq!(program(true), 1);
    ygc::force_collect();
    #[cfg(all(feature = "unstable-stats", not(feature = "concurrent")))]
    assert_eq!(ygc::metrics().live_objects, 0);
}
