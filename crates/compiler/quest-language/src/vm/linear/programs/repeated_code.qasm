qubit[3] d; qubit[2] a; input float e; ry(e) d[1];
for int r in [1:3] { reset a; cx d[0], a[0]; cx d[1], a[0]; cx d[1], a[1]; cx d[2], a[1]; bit m0 = measure a[0]; bit m1 = measure a[1]; bool s = bool(m0); bool t = bool(m1);
 if (s && !t) { x d[0]; } if (s && t) { x d[1]; } if (!s && t) { x d[2]; } }
output bit[3] r = measure d;
