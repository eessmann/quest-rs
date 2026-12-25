input int i; input int j; qubit[3] q; h q[0]; bit a = measure q[0]; h q[1]; cx q[i], q[j]; output bit b = measure q[1];
