use quest_compile::{__macro_support::invoke, Routine, Unitary};

fn removed(body: Routine<Unitary>) {
    let _ = invoke! {
        oracle step[1] = ${body};
        qubit q;
        step q;
    };
}

fn main() {}
