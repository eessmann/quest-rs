use quest_compile::{__macro_support::invoke, Numerical, Routine};

fn forbidden(middle: Routine<Numerical>, outside: Routine<Numerical>) {
    let _ = invoke! {
        routine step[1] = ${middle.conjugated_by(&outside, Default::default()).unwrap()};
        qubit q;
        step q;
    };
}

fn main() {}
