#!/usr/bin/env python3
# Forwards like kubectl port-forward: one process, dies when its "pod" does.
import sys,socket,threading,os,time
a=sys.argv[1:]
R=os.environ["FAKE_KUBECTL_DIR"]
open(R+"/log","a").write("%d %s\n" % (os.getpid(), " ".join(a)))
if a[0]=="config": print("dev\nprod" if "get-contexts" in a else "prod"); sys.exit()
local,remote=a[-1].split(":")
idle=float(os.environ.get("KUBE_IDLE","0"))
s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); s.bind(("127.0.0.1",int(local))); s.listen(8)
print("Forwarding from 127.0.0.1:%s -> %s"%(local,remote),flush=True)
last=[time.time()]
def pump(x,y):
    try:
        while (d:=x.recv(65536)): last[0]=time.time(); y.sendall(d)
    except OSError: pass
    for z in (x,y):
        try: z.shutdown(2)
        except OSError: pass
def watch():
    while True:
        time.sleep(.2)
        if idle and time.time()-last[0]>idle: print("error: lost connection to pod",file=sys.stderr,flush=True); os._exit(1)
threading.Thread(target=watch,daemon=True).start()
while True:
    c,_=s.accept(); u=socket.create_connection(("127.0.0.1",int(remote)))
    for p in ((c,u),(u,c)): threading.Thread(target=pump,args=p,daemon=True).start()
