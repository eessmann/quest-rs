use quest_compile::{circuit, OracleFragment};
fn forbidden(body: OracleFragment) {
    let _ = circuit! {
        oracle block[2] = ${body};
        gate wrapper a, b { block a, b; }
        qubit[2] q;
        inv @ wrapper q[0], q[1];
    };
}
fn main() {}
