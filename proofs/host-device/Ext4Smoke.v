(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Require Import AcceptanceReopen.
Import ListNotations.
Definition phases := [Seed;Reopen].
Theorem writes_only_seed p : writable p=true <-> p=Seed.
Proof. destruct p;cbn;split;congruence. Qed.
Inductive step := Format | Mount | WriteSync | Unmount | Fsck | Compare.
Definition steps p := match p with Seed=>[Format;Mount;WriteSync;Unmount]
 | Reopen=>[Fsck;Mount;Compare;Unmount] end.
(* A callback sees only the disk handle opened with its server's receipt. Its
   steps short-circuit on failure. Closing and reattaching are outer effects. *)
Fixpoint run (ok:step->bool) xs := match xs with []=>true | x::rest=>if ok x then run ok rest else false end.
Lemma run_all ok xs : run ok xs=true <-> forall x, In x xs -> ok x=true.
Proof. induction xs as [|x xs IH];cbn;[intuition|]. destruct (ok x) eqn:E;rewrite ?IH;split;intros H;[intros y [<-|Y];auto|intros y Y;apply H;auto|discriminate|specialize (H x);intuition congruence]. Qed.
Definition pass seed reopen closed1 closed2 := run seed (steps Seed) && closed1 && run reopen (steps Reopen) && closed2.
Theorem pass_exact seed reopen c d : pass seed reopen c d=true <->
 (forall x,In x (steps Seed)->seed x=true) /\ c=true /\
 (forall x,In x (steps Reopen)->reopen x=true) /\ d=true.
Proof. unfold pass;rewrite !andb_true_iff,!run_all;tauto. Qed.
Lemma readonly_steps x : In x (steps Reopen) -> x<>Format /\ x<>WriteSync.
Proof. cbn;intuition congruence. Qed.
Lemma compare_required seed reopen c d : pass seed reopen c d=true -> reopen Compare=true.
Proof. rewrite pass_exact;intros [_ [_ [H _]]];apply H;cbn;auto. Qed.
