qubit data; qubit anc; bool ok = false; output int tries = 0;
while (!ok && tries < 20) { reset anc; h anc; t anc; cx anc, data; h anc; bit m = measure anc; ok = bool(m); tries += 1; }
