use quest_compile::{__macro_support::invoke, Numerical, Routine};

fn forbidden(body: Routine<Numerical>) {
    let _ = invoke! {
        routine step[1] = ${body};
        gate wrap(t) a { if (t > 0.0) { step a; } }
        qubit q;
        wrap(1.0) q;
    };
}

fn main() {}
