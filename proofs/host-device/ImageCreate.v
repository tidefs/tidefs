(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Bool.
Import ListNotations.
(* One target directory entry. Existing includes any occupied entry, even
   a dangling symlink. A private regular file is sized before publication.
   No assumption about startup, flush or power-loss durability is made. *)
Inductive entry := Vacant | Existing (identity:N) | ZeroImage (capacity:N).
Inductive step := Prepare | Size | PublishNoReplace.
Definition program := [Prepare;Size;PublishNoReplace].
Record state := State { target:entry; private_file:option N; published:bool }.
Definition run_step (cap:N) (prepare_ok size_ok publish_ok:bool) s op : option state :=
 match op with
 | Prepare => if prepare_ok then Some (State (target s) (Some 0%N) false) else None
 | Size => match private_file s with Some _ => if size_ok then Some (State (target s) (Some cap) false) else None | None=>None end
 | PublishNoReplace => match target s,private_file s with
   | Vacant,Some n => if publish_ok then Some(State (ZeroImage n) None true) else None
   | _,_ => None end end.
Fixpoint execute cap a b c s ops := match ops with []=>s | op::rest=>
 match run_step cap a b c s op with None=>s | Some s'=>execute cap a b c s' rest end end.
Definition create t cap a b c := execute cap a b c (State t None false) program.
Theorem publish_exact t cap a b c : published (create t cap a b c)=true <-> t=Vacant /\ a=true /\ b=true /\ c=true.
Proof. destruct t,a,b,c;cbn; intuition congruence. Qed.
Theorem visible_result t cap a b c : target (create t cap a b c) = if published (create t cap a b c) then ZeroImage cap else t.
Proof. destruct t,a,b,c; reflexivity. Qed.
Theorem retry_preserves first second a b c :
  target (create (target (create Vacant first true true true)) second a b c)=ZeroImage first /\
  published (create (target (create Vacant first true true true)) second a b c)=false.
Proof. destruct a,b,c;split;reflexivity. Qed.
(* An intervening creator can fill the name between sizing and publication. *)
Theorem late_collision cap winner c : winner<>Vacant ->
 run_step cap true true c (State winner (Some cap) false) PublishNoReplace=None.
Proof. destruct winner;intros H;[contradiction|reflexivity|reflexivity]. Qed.
