qubit[5] q; input uint[8] x;
for int i in [0:4] { if (bool((x >> i) & uint[8](1))) { x q[i]; } }
for int i in [0:4] { int t = 4 - i; h q[t]; for int j in [0:t-1] { ctrl @ p(pi / float(uint[8](1) << (t - j))) q[j], q[t]; } }
swap q[0], q[4]; swap q[1], q[3];
