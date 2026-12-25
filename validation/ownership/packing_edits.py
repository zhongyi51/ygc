"""Measure two transfers of an initialized prefix in isolated git exports."""
from overlay import edit


def experiment(src, variant):
    p = src / "runtime/publish.rs"
    text = p.read_text()
    start = text.index("        buffer.entries.reserve(end - buffer.read);")
    end = text.index("        buffer.read = end;", start)
    if variant == "extend":
        transfer = """
        let available = self.slots[buffer.read..end].iter().map(|slot| {
            // SAFETY: the same single locked reader as in the original loop.
            unsafe { (*slot.get()).take().unwrap() }
        });
        if end == BLOCK {
            // No new byte count can be published until the writer rolls
            // over this full block under the lock currently held here.
            // Includes previously packed entries that have not been drained.
            buffer.bytes = self.pending();
            buffer.entries.extend(available);
        } else {
            // A writer may already have started the next slot.
            buffer.entries.extend(available.inspect(|o| buffer.bytes += o.bytes()));
        }
"""
    elif variant == "copy":
        transfer = """
        let n = end.checked_sub(buffer.read).unwrap();
        if n > 0 {
            assert!(end <= self.slots.len());
            let len = buffer.entries.len();
            buffer.entries.reserve(n);
            // SAFETY: the unique writer published all slots before end
            // and cannot reuse any before rollover under the staging lock.
            // Prefix before read has moved and is never copied twice.
            // UnsafeCell and MaybeUninit preserve the size and alignment.
            // The vector has n free entries distinct from the fixed slots.
            // Neither copy nor set_len calls user code or can unwind.
            unsafe {
                let from = self.slots.as_ptr().add(buffer.read).cast::<Owner>();
                let to = buffer.entries.as_mut_ptr().add(len);
                std::ptr::copy_nonoverlapping(from, to, n);
                buffer.entries.set_len(len + n);
            }
            buffer.read = end;
            if end == BLOCK {
                // Until rollover the byte counter describes exactly this block
                // plus any previous packed but undrained entries.
                buffer.bytes = self.pending();
            } else {
                buffer.bytes += buffer.entries[len..].iter().map(Owner::bytes).sum::<usize>();
            }
        }
"""
        end += len("        buffer.read = end;\n")
    else:
        raise ValueError(variant)
    p.write_text(text[:start] + transfer + text[end:])
    if variant == "copy":
        edit(p, "use std::mem;", "use std::mem::{self, MaybeUninit};")
        edit(p, "UnsafeCell<Option<Owner>>", "UnsafeCell<MaybeUninit<Owner>>")
        edit(p, "UnsafeCell::new(None)", "UnsafeCell::new(MaybeUninit::uninit())")
        edit(p, "unsafe { *self.slots[w.pos].get() = Some(owner) };",
             "unsafe { (*self.slots[w.pos].get()).write(owner) };")
