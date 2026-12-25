# QSVT, weighted sums and Pauli sums as routines, under the control and evidence rules already decided (ADRs 0030, 0034).
import numpy as np, time
rng=np.random.default_rng(122); t0=time.time(); I2=np.eye(2); X=np.array([[0,1],[1,0]]); Y=np.array([[0,-1j],[1j,0]]); Z=np.diag([1,-1]); H=(X+Z)/2**.5
ru=lambda n:(lambda q,r:q*(np.diag(r)/abs(np.diag(r))))(*np.linalg.qr(rng.normal(size=(n,n))+1j*rng.normal(size=(n,n))))
rz=lambda t:np.diag(np.exp([-.5j*t,.5j*t])); ry=lambda t:np.array([[np.cos(t/2),-np.sin(t/2)],[np.sin(t/2),np.cos(t/2)]])
# qubit 0 is the lowest bit; ops: ('g',name,matrix,targets,{qubit:value}) ('call',routine,targets) ('conj',V,A) with V and A lists of ops
def apply(S,M,targets,ctrl):
    N=S.shape[0]; idx=np.arange(N); ok=np.ones(N,bool)
    for q,v in ctrl.items(): ok&=((idx>>q)&1)==v
    for q in targets: ok&=((idx>>q)&1)==0
    base=idx[ok]; rows=[base+sum(((j>>b)&1)<<q for b,q in enumerate(targets)) for j in range(M.shape[0])]
    old=[S[r].copy() for r in rows]
    for a,r in enumerate(rows): S[r]=sum(M[a,b]*old[b] for b in range(M.shape[0]))
def adj(ops): return [('g',o[1],o[2].conj().T,o[3],o[4]) if o[0]=='g' else ('conj',o[1],adj(o[2])) for o in reversed(ops)]
def run(S,ops,ctrl,count):
    for o in ops:
        if o[0]=='g':
            _,name,M,t,c=o; count[(name,bool(ctrl))]=count.get((name,bool(ctrl)),0)+1; apply(S,M,t,{**c,**ctrl})
        else: run(S,o[1],{},count); run(S,o[2],ctrl,count); run(S,adj(o[1]),{},count)     # ADR 0030: only the middle takes the control
def mat(ops,n,ctrl={}): c={}; S=np.eye(2**n,dtype=complex); run(S,ops,ctrl,c); return S,c
def cubes(n,mask,val,lo,hi):                       # disjoint controls covering a compact projector
    free=[q for q in range(n) if not mask>>q&1]; out=[]
    while lo<hi:
        e=min((lo&-lo).bit_length()-1 if lo else 99,(hi-lo).bit_length()-1); c={q:val>>q&1 for q in range(n) if mask>>q&1}
        c.update({q:lo>>i&1 for i,q in enumerate(free) if i>=e}); out.append(c); lo+=1<<e
    return out
def projector(n,cs): return np.diag([float(any(all((i>>q&1)==v for q,v in c.items()) for c in cs)) for i in range(2**n)])
def phi(cs,r,a): return ('conj',[('g','flip',X,[r],c) for c in cs],[('g','rz',rz(2*a),[r],{})])
def qsvt(U,left,right,ph,readout,r,exact=True):
    d=len(ph)-1; b=[]; k=d
    while k>=2:
        b.append(phi(right,r,ph[k])); m=[phi(left,r,ph[k-1])]
        b+= [('conj',U,m)] if exact else U+m+adj(U)
        k-=2
    b+= [phi(right,r,ph[0])] if d%2==0 else [phi(right,r,ph[1])]+U+[phi(left,r,ph[0])]
    h=[('g','h',H,[r],{})]; return [('conj',h,b+[('g','readout',rz(readout),[r],{})])]
def definition(U,L,R,ph,readout):                  # two separate branches, straight from the phases
    n=U.shape[0]; d=len(ph)-1; E=lambda P,a:np.exp(1j*a)*P+np.exp(-1j*a)*(np.eye(n)-P); W=[]
    for s in(1,-1):
        M=np.eye(n,dtype=complex); k=d
        while k>=2: M=U.conj().T@E(L,s*ph[k-1])@U@E(R,s*ph[k])@M; k-=2
        M=E(R,s*ph[0])@M if d%2==0 else E(L,s*ph[0])@U@E(R,s*ph[1])@M
        W.append(M)
    P=[np.diag([1,0]),np.diag([0,1])]; h=np.kron(H,np.eye(n)); return h@np.kron(rz(readout),np.eye(n))@(np.kron(P[0],W[0])+np.kron(P[1],W[1]))@h
def under(M): return np.kron(np.diag([1,0]),np.eye(len(M)))+np.kron(np.diag([0,1]),M)
worst=[0,0]; seen={}
for d in range(0,10):
    for _ in range(4):
        n=3; u=ru(8); U=[('g','query',u,[0,1,2],{})]; ps=[]
        for _ in range(2):
            mask=int(rng.choice([0,4,1])); size=1<<(3-bin(mask).count('1')); lo=int(rng.integers(0,size)); hi=int(rng.integers(lo+1,size+1)); ps.append(cubes(3,mask,int(rng.integers(0,8))&mask,lo,hi))
        ph=rng.uniform(-3,3,d+1); ro=rng.uniform(-3,3); ops=qsvt(U,ps[0],ps[1],ph,ro,3); want=definition(u,projector(3,ps[0]),projector(3,ps[1]),ph,ro)
        got,c=mat(ops,4); worst[0]=max(worst[0],abs(got-want).max())
        got,c2=mat(ops,5,{4:1}); worst[1]=max(worst[1],abs(got-under(want)).max()); seen[d]=(c.get(('query',False),0),c2.get(('query',True),0))
print(f"1 structured QSVT against the two-branch definition, degrees 0-9: {worst[0]:.0e}; the whole transform controlled: {worst[1]:.0e}"); print('  degree: (queries, queries that take the control)',seen)
# a query that is itself a weighted sum
def prep(a,sel):                                    # real amplitudes on two selector qubits
    a=np.sqrt(a); p=lambda x,y:2*np.arctan2(y,x); return [('g','prep',ry(p(np.hypot(a[0],a[1]),np.hypot(a[2],a[3]))),[sel[1]],{}),('g','prep',ry(p(a[0],a[1])),[sel[0]],{sel[1]:0}),('g','prep',ry(p(a[2],a[3])),[sel[0]],{sel[1]:1})]
def lcu(w,kids,sel): al=abs(w).sum(); return [('conj',prep(abs(w)/al,sel),[('g','term',k*np.exp(1j*np.angle(x)),t,{sel[0]:j&1,sel[1]:j>>1}) for j,(x,(k,t)) in enumerate(zip(w,kids))])]
e=[0,0,0]; cnt=None
for d in(1,2,5,6):
    w=rng.normal(size=4)+1j*rng.normal(size=4); kids=[(ru(2),[0]) for _ in range(4)]; L=lcu(w,kids,[1,2]); u,_=mat(L,3); al=abs(w).sum(); e[0]=max(e[0],abs(u[:2,:2]-sum(x*k for x,(k,_) in zip(w,kids))/al).max())
    ps=cubes(3,6,0,0,2); ph=rng.uniform(-3,3,d+1); ops=qsvt(L,ps,ps,ph,.7,3); want=definition(u,projector(3,ps),projector(3,ps),ph,.7)
    e[1]=max(e[1],abs(mat(ops,4)[0]-want).max()); g,c=mat(ops,5,{4:1}); e[2]=max(e[2],abs(g-under(want)).max()); cnt=(d,{k:v for k,v in c.items() if k[0] in('prep','term')})
print(f"2 weighted sum: block {e[0]:.0e}, inside QSVT {e[1]:.0e}, controlled {e[2]:.0e}; at degree {cnt[0]} the control reaches {sum(v for k,v in cnt[1].items() if k[1])} of {sum(cnt[1].values())} sum gates")
# a Pauli sum
names={'I':I2,'X':X,'Y':Y,'Z':Z}; H4=[(.75,'XX'),(-1.25,'ZI'),(.5,'YZ'),(-.25,'YY')]; dense=sum(c*np.kron(names[p[0]],names[p[1]]) for c,p in H4)
bl=[]
for order in range(6):
    T=[H4[i] for i in rng.permutation(4)]; w=np.array([c for c,_ in T],dtype=complex); u,_=mat(lcu(w,[(np.kron(names[p[0]],names[p[1]]),[0,1]) for _,p in T],[2,3]),4); bl.append(abs(u[:4,:4]-dense/2.75).max())
print(f"3 Pauli sum block encoding, alpha = sum of |weights| exactly 11/4: {max(bl):.0e} over 6 term orders")
# evidence: the query is off by eps, and a query that is unitary only to a tolerance
r=[];
for d in(1,2,5,8):
    u=ru(8); G=rng.normal(size=(8,8)); G=G+G.T; w,V=np.linalg.eigh(G/np.linalg.norm(G,2)*1e-3); v=(V*np.exp(1j*w))@V.T@u; eps=np.linalg.norm(u-v,2); ps=cubes(3,4,0,0,4); ph=rng.uniform(-3,3,d+1)
    A,B=[mat(qsvt([('g','query',m,[0,1,2],{})],ps,ps,ph,.7,3),4)[0] for m in(u,v)]; r.append(np.linalg.norm(A-B,2)/(d*eps)); 
print(f"4 query off by eps: transform off by at most {max(r):.2f} of degree*eps, which is what the evidence table gives")
u=ru(8)@(np.eye(8)+1e-6*rng.normal(size=(8,8))); ps=cubes(3,4,0,0,4); ph=rng.uniform(-3,3,9); bad=[]
for ex in(True,False):
    ops=qsvt([('g','query',u,[0,1,2],{})],ps,ps,ph,.7,3,ex); full,_=mat(ops,4); g,c=mat(ops,5,{4:1}); bad.append((abs(g-under(full)).max(),c.get(('query',True),0)))
print(f"5 matrix unitary only to 1e-6, degree 8: as a conjugation the controlled transform is wrong by {bad[0][0]:.0e}; with plain calls {bad[1][0]:.0e}, but all {bad[1][1]} queries take the control"); print(round(time.time()-t0,1),'s')
