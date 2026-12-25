use quest::{Environment, circuit};
fn main() {
    let environment = Environment::builder().build().unwrap();
    let prepared = environment.prepare(circuit! { qubit q; reset q; }.unwrap().verify().unwrap().compile().unwrap()).unwrap();
    drop(environment);
    drop(prepared);
}
