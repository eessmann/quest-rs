use quest_compile::{__macro_support::invoke, Numerical, Routine};
fn forbidden(body: Routine<Numerical>) {
    let _ = invoke! {
        routine step[1] = ${body};
        qubit q;
        inv @ step q;
    };
}
fn main() {}
