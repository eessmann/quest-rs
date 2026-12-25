qubit[5] q; input uint[8] x;
for int i in [0:4] { if (bool((x >> i) & uint[8](1))) { x q[i]; } }
for int i in [0:4] { h q[i]; for int j in [i+1:4] { ctrl @ p(pi / float(j - i + 1)) q[j], q[i]; } }
