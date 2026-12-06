(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
Section Repair.
Context {Record:Type}.
(* After graph verification: unused pair, sole surviving record, mirrored
   record, or two valid records left by an interrupted rotation. A pair with
   no valid witness besides an unused blank pair is rejected by recovery. *)
Inductive pair := Empty | Single (r:Record) | Mirror (r:Record) | Split (old next:Record).
Definition records p:= match p with Empty=>[] |Single r|Mirror r=>[r]|Split x y=>[x;y] end.
Definition restore p:= match p with Empty=>Some Empty|Single r|Mirror r=>Some(Mirror r)|Split _ _=>None end.
Definition run p q:=match restore p,restore q with Some x,Some y=>Some(x,y)|_,_=>None end.
Theorem copy_preserves p r : restore p=Some r -> records p=records r /\ restore r=Some r.
Proof. destruct p;cbn;intros H;inversion H;auto. Qed.
Theorem split_no_plan p x y : run p (Split x y)=None /\ run (Split x y) p=None.
Proof. destruct p;split;reflexivity. Qed.
Theorem replay p q x y : run p q=Some(x,y) -> run x y=Some(x,y) /\ run x q=Some(x,y).
Proof. destruct p,q;cbn;intros H;inversion H;auto. Qed.
(* Receipt: same ordered retained roots, both copies of each verified root
   agree, and each unused pair is still blank. No successor is published. *)
Definition accept same even odd := same && even && odd.
Theorem receipt_exact s e o : accept s e o=true <-> s=true /\ e=true /\ o=true.
Proof. destruct s,e,o;cbn;intuition congruence. Qed.
End Repair.
