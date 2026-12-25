def fix(qubit[3] r, int limit) -> int { for int i in [0:2] { bit b = measure r[i]; if (bool(b)) { return i; } if (i == limit) { return -1; } h r[i]; } return 7; }
input int limit; qubit[3] q; h q; output int first = fix(q, limit); h q[0]; output bit c = measure q[1];
