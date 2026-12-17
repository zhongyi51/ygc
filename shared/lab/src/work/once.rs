//! A one-time back edge is immutable after initialization. All intermediate
//! evaluation still borrows Rust parameters. This is a layout ablation.
use super::{execute, Gc, Trace};
use std::sync::OnceLock;

#[derive(Trace)]
struct Env {
    binding: u32,
    parent: Option<Gc<Env>>,
    closure: OnceLock<Gc<Env>>,
}
impl Env {
    fn eval(&self, code: &[u8], arg: u32) -> u32 {
        execute(
            code,
            &self.binding,
            &self.parent.as_ref().unwrap().binding,
            arg,
        )
    }
}

pub(super) struct Single {
    code: [u8; 10],
    slots: Vec<Option<Gc<Env>>>,
    borrowed: bool,
    first: usize,
}
impl Single {
    pub(super) fn new(borrowed: bool, seed: u32) -> Self {
        Self {
            code: std::hint::black_box([0, 1, 3, 2, 4, 1, 2, 5, 3, 6]),
            slots: vec![None; 256],
            borrowed,
            first: ((super::next(seed) >> 8) & 255) as usize,
        }
    }
    pub(super) fn borrow_value(&self) -> &u32 {
        &self.slots[self.first].as_ref().unwrap().binding
    }
    #[inline]
    pub(super) fn step(&mut self, i: u32, r: u32, sum: u32) -> u32 {
        let arg = sum.wrapping_add(i);
        let value = if self.borrowed && i & 15 != 0 {
            execute(&self.code, &(r ^ i), &r, arg)
        } else {
            let parent = Gc::new(Env {
                binding: r,
                parent: None,
                closure: OnceLock::new(),
            });
            let child = Gc::new(Env {
                binding: r ^ i,
                parent: Some(parent.clone()),
                closure: OnceLock::new(),
            });
            assert!(parent.closure.set(child).is_ok());
            let env = parent.closure.get().unwrap();
            if i & 15 == 0 {
                self.slots[((r >> 8) & 255) as usize] = Some(env.clone());
            }
            env.eval(&self.code, arg)
        };
        let mut sum = sum.wrapping_add(value).rotate_left(7);
        if i & 31 == 0 {
            if let Some(env) = &self.slots[((r >> 16) & 255) as usize] {
                sum ^= env.eval(&self.code, i);
            }
        }
        sum
    }
    pub(super) fn finish(&self, mut sum: u32) -> u32 {
        for x in self.slots.iter().flatten() {
            sum ^= x.binding;
        }
        sum
    }
}
