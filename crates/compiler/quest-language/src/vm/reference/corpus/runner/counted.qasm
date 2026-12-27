gate pulse a, b {
    cx a, b;
    gphase(pi / 4);
}
input int count;
input int i;
input int j;
qubit[2] q;
qubit[2] target;
negctrl @ pow(count) @ pow(-1) @ pulse q[i], q[j], target;
pow(count) @ cx q[i], target;
