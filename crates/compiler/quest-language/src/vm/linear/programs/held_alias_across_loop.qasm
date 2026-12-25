input int k; qubit[5] q; let hub = q[k]; h hub;
for int i in [0:4] { if (i != k) { cx hub, q[i]; } }
output bit r = measure hub;
