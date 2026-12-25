input int n; qubit[3] q; x q[0]; bit c = measure q[1]; h q[2]; int a = 1 / n; cx q[0], q[2]; output int r = a; output bit d = measure q[2];
