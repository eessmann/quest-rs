gate leaf(t) a { x a; rz(1.0 / t) a; }
gate level1(t) a { leaf(t) a; leaf(t - 1.0) a; }
gate level2(t) a { level1(t) a; level1(t - 2.0) a; }
gate level3(t) a { level2(t) a; level2(t - 4.0) a; }
gate level4(t) a { level3(t) a; level3(t - 8.0) a; }
gate level5(t) a { level4(t) a; level4(t - 16.0) a; }
gate level6(t) a { level5(t) a; level5(t - 32.0) a; }
gate level7(t) a { level6(t) a; level6(t - 64.0) a; }
gate level8(t) a { level7(t) a; level7(t - 128.0) a; }
gate level9(t) a { level8(t) a; level8(t - 256.0) a; }
gate level10(t) a { level9(t) a; level9(t - 512.0) a; }
qubit flag;
qubit data;
inv @ negctrl @ level10(1023.0) flag, data;
