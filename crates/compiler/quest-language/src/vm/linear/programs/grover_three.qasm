gate mark a, b, c { ctrl(2) @ z a, b, c; }
gate diffuse a, b, c { h a; h b; h c; x a; x b; x c; ctrl(2) @ z a, b, c; x a; x b; x c; h a; h b; h c; }
qubit[3] q; h q;
for int k in [1:2] { mark q[0], q[1], q[2]; diffuse q[0], q[1], q[2]; }
output bit[3] r = measure q;
