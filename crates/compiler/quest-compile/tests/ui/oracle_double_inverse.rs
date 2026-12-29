use quest_compile::{circuit, OracleFragment};
fn forbidden(body: OracleFragment) {
    let _ = circuit! {
        oracle block[1] = ${body};
        gate inner a { block a; }
        gate outer a { inner a; }
        qubit q;
        inv @ inv @ pow(0) @ outer q;
    };
}
fn main() {}
