input float dt; qubit[6] q; x q[0]; x q[3];
for int s in [1:4] {
 for int i in [0:4] { cx q[i], q[i+1]; rz(2*dt) q[i+1]; cx q[i], q[i+1]; }
 for int i in [0:5] { rx(2*dt) q[i]; }
}
