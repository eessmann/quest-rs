input bool f; qubit[4] q; h q[0];
if (f) { x q[1]; cx q[1], q[2]; } else { z q[3]; }
cx q[0], q[1]; h q[3];
