//! Exhaust the SC event interleavings of two clone/drop pairs and one
//! sampling window. The reset event represents the completed arming fence.
//! This is independent of the graph model in snapshot.rs. It does not
//! model weak hardware or the implementation of the Rust memory model.
#![cfg(not(miri))]

#[derive(Clone, Copy, Default)]
struct Window {
    step: [u8; 3],
    increments: usize,
    published: usize,
    sampled: usize,
    at_cut: usize,
    notify: [bool; 2],
    flag: bool,
}

impl Window {
    fn collector(&mut self) {
        match self.step[2] {
            0 => self.flag = false,
            1 => self.sampled = self.increments,
            2 => self.at_cut = self.published,
            _ => unreachable!(),
        }
    }

    fn copier(&mut self, id: usize, broken: bool) {
        match self.step[id] {
            0 => self.increments += 1,
            1 if broken => self.published += 1,
            1 => self.notify[id] = !self.flag,
            2 if broken => self.notify[id] = !self.flag,
            2 => self.flag |= self.notify[id],
            3 if broken => self.flag |= self.notify[id],
            3 => self.published += 1,
            4 => {
                self.published -= 1;
                self.increments -= 1;
            }
            _ => unreachable!(),
        }
    }

    fn search(self, broken: bool, totals: &mut [usize; 2]) {
        if self.step[2] == 3 {
            // Observe the sticky flag here. Later notices can only keep
            // extra objects alive. The permanent source count cancels.
            totals[0] += 1;
            totals[1] += usize::from(!self.flag && self.at_cut > self.sampled);
            return;
        }
        for id in 0..3 {
            let mut next = self;
            if id == 2 {
                next.collector();
            } else if self.step[id] < 5 {
                next.copier(id, broken);
            } else {
                continue;
            }
            next.step[id] += 1;
            next.search(broken, totals);
        }
    }
}

#[test]
fn a_copy_must_not_escape_before_the_sticky_notice() {
    let start = Window {
        flag: true,
        ..Window::default()
    };
    let mut correct = [0, 0];
    let mut early = [0, 0];
    start.search(false, &mut correct);
    start.search(true, &mut early);
    assert_eq!(correct[0], 45_473);
    assert_eq!(correct[0], early[0]);
    assert_eq!(correct[1], 0);
    assert_eq!(early[1], 260);
    println!(
        "{} ordered prefixes, {} failures with early escape",
        correct[0], early[1]
    );
}
