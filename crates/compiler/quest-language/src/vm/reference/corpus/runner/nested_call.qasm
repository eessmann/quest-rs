gate inner(theta) a {
    h a;
    rz(pi / theta) a;
}
gate outer(theta) a {
    x a;
    inner(theta) a;
    rx(sqrt(theta - 1.0)) a;
}
input float theta;
input int count;
qubit flag;
qubit[2] data;
h flag;
output bit coin = measure flag;
reset data[0];
negctrl @ pow(count) @ outer(theta) flag, data;
output bit[2] sample = measure data;
reset data;
