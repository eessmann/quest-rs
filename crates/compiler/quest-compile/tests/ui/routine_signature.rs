use quest_compile::{__macro_support::invoke, Routine, Unitary};

fn missing_angle(body: Routine<Unitary>) {
    let _ = invoke! {
        routine pulse(theta)[1] = ${body};
        gate wrap a { pulse a; }
        qubit q;
        wrap q;
    };
}

fn missing_wire(body: Routine<Unitary>) {
    let _ = invoke! {
        routine pair[2] = ${body};
        qubit q;
        pair q;
    };
}

fn main() {}
