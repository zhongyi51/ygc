// No reference to the pair escapes this call. Store the two nodes on the
// stack. A local edge is an index, a link into the persistent graph is a
// Rust borrow. After entering the table we cannot return to this fresh pair.
fn temporary_pair(a: &Node, b: &Node, id: u32, mut state: u32) -> u32 {
    use Link::{Borrow, Local};
    enum Link<'a> {
        Borrow(&'a Node),
        Local(usize),
    }
    let links = [
        [Borrow(a), Borrow(b), Local(1), Borrow(b)],
        [Local(0), Borrow(b), Borrow(a), Borrow(b)],
    ];
    let mut index = 1;
    for remaining in (0..6).rev() {
        state = state.rotate_left(5).wrapping_add(id + index as u32);
        match links[index][(state >> 30) as usize] {
            Borrow(node) => return walk(node, state, remaining),
            Local(j) => index = j,
        }
    }
    state.rotate_left(5).wrapping_add(id + index as u32)
}
