use quest_compile::{__macro_support::invoke, Numerical, Routine, Unitary};

fn cancelled(body: Routine<Numerical>) {
    let _ = invoke! {
        routine step[1] = ${body};
        gate inner a { if (false) { step a; } }
        gate outer a { inner a; }
        qubit q;
        inv @ inv @ outer q;
    };
}

fn negative(body: Routine<Unitary>) {
    let weak: Routine<Numerical> = body.into();
    let _ = invoke! {
        routine step[1] = ${weak};
        gate wrap a { step a; }
        qubit q;
        pow(0) @ pow(-2) @ wrap q;
    };
}

fn signed(body: Routine<Numerical>) {
    let _ = invoke! {
        routine step[1] = ${body};
        gate wrap a { step a; }
        input int n;
        qubit q;
        if (false) { pow(n) @ wrap q; }
    };
}

fn main() {}
