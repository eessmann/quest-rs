gate pulse a {
    gphase(pi / 4);
    x a;
    s a;
}
qubit positive;
qubit[2] data;
qubit negative;
inv @ negctrl @ ctrl @ pow(3) @ pulse negative, positive, data;
