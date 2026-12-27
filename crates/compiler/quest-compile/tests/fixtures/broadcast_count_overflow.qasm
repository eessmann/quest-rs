// The body of g21 has 8^21 = 2^63 rotations. Two lanes overflow a 64-bit count.
gate g0 a { rz(0.15) a; }
gate g1 a { g0 a; g0 a; g0 a; g0 a; g0 a; g0 a; g0 a; g0 a; }
gate g2 a { g1 a; g1 a; g1 a; g1 a; g1 a; g1 a; g1 a; g1 a; }
gate g3 a { g2 a; g2 a; g2 a; g2 a; g2 a; g2 a; g2 a; g2 a; }
gate g4 a { g3 a; g3 a; g3 a; g3 a; g3 a; g3 a; g3 a; g3 a; }
gate g5 a { g4 a; g4 a; g4 a; g4 a; g4 a; g4 a; g4 a; g4 a; }
gate g6 a { g5 a; g5 a; g5 a; g5 a; g5 a; g5 a; g5 a; g5 a; }
gate g7 a { g6 a; g6 a; g6 a; g6 a; g6 a; g6 a; g6 a; g6 a; }
gate g8 a { g7 a; g7 a; g7 a; g7 a; g7 a; g7 a; g7 a; g7 a; }
gate g9 a { g8 a; g8 a; g8 a; g8 a; g8 a; g8 a; g8 a; g8 a; }
gate g10 a { g9 a; g9 a; g9 a; g9 a; g9 a; g9 a; g9 a; g9 a; }
gate g11 a { g10 a; g10 a; g10 a; g10 a; g10 a; g10 a; g10 a; g10 a; }
gate g12 a { g11 a; g11 a; g11 a; g11 a; g11 a; g11 a; g11 a; g11 a; }
gate g13 a { g12 a; g12 a; g12 a; g12 a; g12 a; g12 a; g12 a; g12 a; }
gate g14 a { g13 a; g13 a; g13 a; g13 a; g13 a; g13 a; g13 a; g13 a; }
gate g15 a { g14 a; g14 a; g14 a; g14 a; g14 a; g14 a; g14 a; g14 a; }
gate g16 a { g15 a; g15 a; g15 a; g15 a; g15 a; g15 a; g15 a; g15 a; }
gate g17 a { g16 a; g16 a; g16 a; g16 a; g16 a; g16 a; g16 a; g16 a; }
gate g18 a { g17 a; g17 a; g17 a; g17 a; g17 a; g17 a; g17 a; g17 a; }
gate g19 a { g18 a; g18 a; g18 a; g18 a; g18 a; g18 a; g18 a; g18 a; }
gate g20 a { g19 a; g19 a; g19 a; g19 a; g19 a; g19 a; g19 a; g19 a; }
gate g21 a { g20 a; g20 a; g20 a; g20 a; g20 a; g20 a; g20 a; g20 a; }
input int n;
qubit[2] q;
if (n == 1) { g21 q; } else { g0 q; }
