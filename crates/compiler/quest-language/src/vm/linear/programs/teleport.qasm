input float theta; qubit[3] q; bit a; bit b;
ry(theta) q[0]; h q[1]; cx q[1], q[2]; cx q[0], q[1]; h q[0];
a = measure q[0]; b = measure q[1];
if (bool(b)) { x q[2]; } if (bool(a)) { z q[2]; }
output bit r = measure q[2];
