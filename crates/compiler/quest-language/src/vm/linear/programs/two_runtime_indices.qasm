input int i; input int j; qubit[4] q; h q; cx q[i], q[j]; output bit[4] c = measure q;
