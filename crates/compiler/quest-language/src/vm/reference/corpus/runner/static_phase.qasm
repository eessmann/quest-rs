gate twist(t) a, b {
    pow(-2) @ gphase(t);
    gphase(-0.0);
    negctrl @ ctrl @ gphase(1) b, a;
    cx b, a;
    gphase(pi/8.0);
}
gate wrap(t) a,b,c,d {
    ctrl @ negctrl @ inv @ pow(3) @ twist(t) c,a,d,b;
}
qubit[4] q;
gphase(-0.0);
wrap(pi/4.0) q[3],q[1],q[0],q[2];
inv @ wrap(0) q[0],q[1],q[3],q[2];
