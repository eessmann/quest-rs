use quest_compile::{circuit, OracleFragment};
fn forbidden(body: OracleFragment) {
    let _ = circuit! {
        oracle block[2] = ${body};
        qubit[2] q;
        int n = -1;
        pow(n) @ block q[0], q[1];
    };
}
fn main() {}
