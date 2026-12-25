qubit[6] q; h q[0];
for int i in [0:4] { cx q[i], q[i+1]; }
output bit[6] c = measure q;
