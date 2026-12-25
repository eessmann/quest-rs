input array[int, 4] p; qubit[4] q; h q[0]; cx q[0], q[1]; ry(0.4) q[2];
for int i in [0:3] { if (p[i] != i) { swap q[i], q[p[i]]; } }
