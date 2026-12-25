qubit[2] q; h q[0]; bit b = measure q[0]; if (bool(b)) { x q[1]; end; } qubit r; h r; cx r, q[1];
