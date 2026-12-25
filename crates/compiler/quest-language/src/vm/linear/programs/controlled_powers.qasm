input int k; gate step(a) t { rx(a) t; rz(a) t; } qubit[3] c; qubit t; h c; ry(0.7) t; int n = 1;
for int i in [0:2] { pow(n) @ ctrl @ step(0.3) c[i], t; n = n * 2; } inv @ step(0.2) t; pow(k) @ step(0.1) t;
