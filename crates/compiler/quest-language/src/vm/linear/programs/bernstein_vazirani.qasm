input uint[8] secret; qubit[5] q; qubit a; x a; h a; h q;
for int i in [0:4] { if (bool((secret >> i) & uint[8](1))) { cx q[i], a; } }
h q; output bit[5] r = measure q;
