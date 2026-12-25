def mix(qubit a, qubit b) { cx a, b; rz(0.3) b; cx a, b; }
input int k; qubit[4] q; h q; let hub = q[k];
if (k != 3) { mix(hub, q[3]); } t hub; if (k != 0) { mix(hub, q[0]); } h hub;
