extern crate ygc;

use std::marker::PhantomData;

use ygc::Gc;

enum Uninhabited {}

#[test]
fn phantom_data() {
    let _x: Gc<PhantomData<Uninhabited>> = Gc::new(PhantomData);
    let _: Gc<PhantomData<str>> = Gc::new(PhantomData);
}
