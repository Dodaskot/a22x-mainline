"""Finite, invented requests and SEC rows, without expected answers."""
from pathlib import Path
import sys

lines=[]
names=set()


def case(name,slot,*steps):
    name=f"{name}-{slot}"
    assert name not in names
    names.add(name)
    last=0
    for i,step in enumerate([(0,"init",""),*steps]):
        ms,op,arg,*override=step
        assert last<=ms
        last=ms
        lane=override[0] if override else slot
        lines.append(f"{name}\t{i}\t{op}\t{lane}\t{ms}\t{arg.encode().hex()}\n")


def row(slot,seq,text,stamp=None):
    return f"{seq} {seq if stamp is None else stamp} ipc{slot} {text}\n"


def text(status=1,body=b"OK",dcs=0x44):
    return "0c08/3 "+(bytes([status,dcs,len(body)])+body).hex()


def poll(ms,*rows):
    return ms,"poll","".join(rows)


def add_cases():
    init=(0,"Initiate","*00#")
    answer=(2,"Respond","1")
    cancel=(2,"Cancel","")
    verdict="8001/2 0c08012481"
    management="8001/2 0c07032481"
    accepted="8001/2 0c08010080"
    for slot in (0,1):
        other=1-slot
        menu=row(slot,1,text(2,b"Menu"))
        end=row(slot,2,text())
        first=row(slot,1,text())
        refused=row(slot,1,verdict)
        case("swapped-while-prepared",slot,(1,"prepared",""),(2,"current",""))
        case("unusable",slot,(0,"blocked",""),init)
        case("valid-write",slot,init,(1,"prewrite",""),poll(2,first))
        case("lost-before-write",slot,init,(1,"replace",""),(2,"prewrite",""))
        case("lost-before-reply",slot,init,poll(1,menu),(2,"replace",""),(3,"prewrite",""))
        case("active",slot,(0,"current",""),init,(0,"current",""),poll(1,first),(2,"current",""),poll(3,first))
        case("menu",slot,init,poll(1,menu),(1,"current",""),answer,poll(3,menu,end),poll(4,menu,end))
        case("menu-no-wait",slot,init,poll(1,menu),poll(2,menu,end))
        case("two-menus",slot,init,poll(1,menu),answer,poll(3,row(slot,2,text(2,b"Next"))),
             (4,"Respond","2"),poll(5,row(slot,3,text(body=b"done"))))
        case("cancel-active",slot,init,cancel,(3,"current",""),(5,"Cancel",""))
        case("cancel-menu",slot,init,poll(1,menu),cancel,(4,"current",""))
        case("cancel-idle",slot,cancel)
        case("cancel-foreign",slot,init,(1,"Cancel","",other),poll(2,first))
        case("busy-foreign",slot,init,(1,"Initiate","*00#",other),(2,"Respond","2",other),poll(3,first))
        case("pending",slot,init,(1,"Initiate","*00#"),(2,"Respond","2"),poll(3,first))
        case("busy-menu",slot,init,poll(1,menu),(2,"Initiate","*00#"),answer,poll(3,end))
        case("reply-idle",slot,answer)
        case("accepted",slot,init,poll(1,row(slot,1,accepted)),poll(2,end))
        case("refused",slot,init,poll(1,refused),poll(2,refused))
        case("menu-refused",slot,init,poll(1,menu),answer,poll(3,row(slot,2,verdict)))
        case("reject-write",slot,(0,"refuse","1"),init,(1,"current",""))
        case("reject-reply",slot,init,poll(1,menu),(1,"refuse","1"),answer,(3,"refuse","0"),(4,"Respond","1"),poll(5,end))
        case("reject-cancel",slot,init,(1,"refuse","1"),cancel,poll(3,first))
        case("sec-missing",slot,(0,"no-read",""),init)
        case("incomplete-boundary",slot,(0,"load",first.rstrip()),init)
        case("preexisting",slot,(0,"load",first),init,poll(1,first),poll(2,first,end))
        case("older-reply",slot,init,poll(1,row(other,1,text(2,b"foreign"))),poll(2,end))
        case("passive",slot,poll(1,first))
        case("passive-menu",slot,poll(1,menu))
        case("old-registration",slot,init,(1,"replace",""),(1,"current",""),(2,"rebind",""),(2,"current",""))
        case("old-menu",slot,init,poll(1,menu),(2,"replace",""),(3,"current",""),(4,"rebind",""),(4,"current",""))
        case("other-registration",slot,init,(1,"replace","",other),(2,"current",""),poll(3,first))
        case("hold",slot,init,(1,"replace",""),(1,"current",""),(1,"rebind",""),
             (2,"Initiate","*00#"),poll(30002,row(slot,1,text(),stamp=5)),
             (30003,"Initiate","*00#"),poll(30004,row(slot,2,text(),stamp=30004)))
        case("read-failure",slot,init,(5,"fail",""),(30001,"fail",""),(30002,"fail",""))
        case("deadline-exact",slot,init,poll(30000,""))
        case("deadline-near",slot,init,poll(29999,""),poll(30001,""))
        case("delayed-valid",slot,init,poll(30001,row(slot,1,text(body=b"late"),29000)))
        case("foreign-timeout",slot,init,poll(30001,row(other,1,text())))
        case("batch",slot,init,poll(5,menu,end),poll(6,menu,end))
        case("overlap",slot,init,poll(1,first),poll(2,first,end))
        case("bad-tail",slot,init,poll(1,first.rstrip()))
        case("invalid-interior",slot,init,poll(2,"bad\n",first))
        case("gap",slot,init,poll(3,row(slot,3,text())))
        case("legacy",slot,(0,"legacy","0"),init,poll(2,row(slot,1,"0000/0 ff"),end),
             poll(3,row(slot,1,"0000/0 ff"),end))
        case("shared",slot,(0,"legacy","0"),(0,"management","0!"),
             (0,"load",row(0,1,management)),init,
             poll(3,row(0,1,management),row(0,2,management),row(slot,3,text())))
        case("shared-continue",slot,(0,"legacy","0"),(0,"management","0"),init,
             poll(4,row(1,1,management),row(0,2,management),row(0,3,"8001/2 0c07030080"),row(slot,4,text())))
        case("dedicated-management",slot,(0,"management","0"),init,
             poll(2,row(0,1,management),end))
        case("ignore-other",slot,init,poll(3,row(slot,1,"8001/2 0c07010080"),
             row(slot,2,"0000/0 aa"),row(slot,3,text())))
        for code in (0,1,3,4,5,6,7,255):
            case(f"status-{code}",slot,init,poll(1,row(slot,1,text(code,b""))))
        for code in (3,5,99):
            case(f"with-text-{code}",slot,init,poll(1,row(slot,1,text(code,b"message"))))
        for value_id,value in enumerate(["", "a"*183, "😀", "a"*182, "^"*91, "^"*92,"*#0#","^[]{}~€","abc\r\n"]):
            case(f"argument-{value_id}",slot,(0,"Initiate",value))
        for dcs,body in [(0x48,"тест😀".encode("utf-16-be")),(0x11,b"en\x00A"),
                         (0x0f,b"\x41"),(0x44,b"\xe0\xff"),(0x48,b"\x00")]:
            case(f"dcs-{dcs}-{len(body)}",slot,init,poll(1,row(slot,1,text(1,body,dcs))))

    proof=poll(3,row(0,1,verdict),row(0,2,"0c08/3 050f00"))
    start=(4,"Initiate","*00#")
    ready=(0,"ready","service")
    first=(ready,init,proof,start)
    menu=(5,"event","0000000000000002 need TWVudQ==")
    finish=(8,"event","0000000000000002 result T0s=")
    case("cancel-probe",0,ready,init,cancel,proof)
    case("cancel-half-proof",0,ready,init,poll(1,row(0,1,verdict)),cancel,poll(3,row(0,2,"0c08/3 050f00")))
    case("daemon-unsupported",0,(0,"ready","daemon"),init,proof,start)
    case("service-answer",0,*first,menu,(6,"Respond","1"),finish)
    case("service-result",0,*first,finish)
    case("service-passive",0,*first,poll(5,row(0,3,text(body=b"ignored"))),finish)
    case("service-cancel",0,*first,(5,"Cancel",""))
    case("service-cancel-menu",0,*first,menu,(6,"Cancel",""))
    case("service-changed",0,*first,(5,"replace",""),(6,"current",""))
    case("service-lost-menu",0,*first,menu,(6,"replace",""),(7,"prewrite",""))
    case("service-foreign",0,ready,init,proof,(4,"Initiate","*00#",1),poll(5,row(1,3,text())))
    case("service-proof-late",0,ready,init,poll(5,row(0,1,verdict)),poll(1505,row(0,2,"0c08/3 050f00")))
    case("service-proof-timeout",0,ready,init,poll(5,row(0,1,verdict)),poll(1506,row(0,1,verdict)))
    case("service-refusal-reverse",0,ready,init,poll(3,row(0,1,"0c08/3 050f00"),row(0,2,verdict)),start,finish)


if __name__=="__main__":
    add_cases()
    Path(sys.argv[1]).write_text("".join(lines))
    print(len(names),"queues",len(lines),"rows")
