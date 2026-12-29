use quest_compile::{__macro_support::invoke, Effectful, Routine};

fn forbidden(body: Routine<Effectful>) {
    let _ = invoke! {
        routine step[1] = ${body};
        gate wrap a { step a; }
        qubit q;
        inv @ wrap q;
    };
}

fn unused(body: Routine<Effectful>) {
    let _ = invoke! {
        routine step[1] = ${body};
    };
}

fn main() {}
