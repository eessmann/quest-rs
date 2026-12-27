use quest_compile::{circuit, OracleFragment};
fn forbidden(body: OracleFragment) {
    let _ = circuit! {
        oracle block[1] = ${body};
        gate inner a { block a; }
        gate unused a {
            if (false) {
                pow(0) @ pow(-2) @ pow(-3) @ inner a;
            }
        }
    };
}
fn main() {}
