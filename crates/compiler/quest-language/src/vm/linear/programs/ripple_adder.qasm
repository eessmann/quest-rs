gate maj a, b, c { cx c, b; cx c, a; ccx a, b, c; }
gate uma a, b, c { ccx a, b, c; cx c, a; cx a, b; }
input uint[8] x; input uint[8] y; qubit[3] a; qubit[3] b; qubit cin; qubit cout;
for int i in [0:2] { if (bool((x >> i) & uint[8](1))) { x a[i]; } if (bool((y >> i) & uint[8](1))) { x b[i]; } }
maj cin, b[0], a[0]; for int i in [1:2] { maj a[i-1], b[i], a[i]; } cx a[2], cout;
for int i in [0:1] { int k = 2 - i; uma a[k-1], b[k], a[k]; } uma cin, b[0], a[0];
output bit[3] s = measure b; output bit carry = measure cout;
