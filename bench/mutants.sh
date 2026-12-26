#!/bin/bash
# Each rule broken on purpose: a test has to fail
cd $1; D=crates/video/src/h264/encode
T() { { cargo test -p craft-video --no-default-features --features h264,threads --lib encode::tests; cargo test -p craft-video --no-default-features --features h264,threads --test it what_rests; } 2>&1 | grep -E '^test .*(ok|FAILED)$|^error' | sort | uniq -c; }
echo "as it is"; T
m() { echo "== $1: $3 -> $4"; cp $D/$2 /tmp/keep; F=$D/$2 A="$3" B="$4" python3 -c 'import os;p=os.environ["F"];s=open(p).read();a=os.environ["A"];assert s.count(a)==1,s.count(a);open(p,"w").write(s.replace(a,os.environ["B"]))' && T; cp /tmp/keep $D/$2; }
m source rest.rs 'f.source == source &&' 'f.source <= source &&'
m reference rest.rs 'r.numbers[i] == f.reference)' 'r.numbers[i] >= f.reference)'
m quantiser rest.rs 'f.skip.at(st, qp(i))' '(f.skip.at(st, qp(i)) || qp(i) > 0)'
m coarser rest.rs '(known >> qp) & 1 != 0' '(known << (63 - qp)) != 0'
m twoRefs rest.rs 'r.numbers[i] != reference)' 'r.numbers[i] > u64::MAX - 1)'
m deblocked rest.rs '!alone || same_block(now, &reference.frame, mx, my)' 'alone || !alone'
m motionP slice/macroblock.rs 'self.pskip_mv(mx, my) != Mv::ZERO' 'mx > 9999'
m motionB slice/macroblock.rs 'mvs != [[Mv::ZERO; 4]; 2]' 'mx > 9999'
