(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool Arith.PeanoNat.
Require Import RootPublication WriterSchedule.
Import ListNotations.
(* Blank/damaged sectors have no trusted record. An authentic predecessor
   may be replaced only in the old primary of a backup-first rotation. *)
Inductive evidence := Missing | Exact | TwoBehind | Foreign.
Inductive plan := Refuse | Already | Restore (dest:copy).
Definition choose primary backup := match primary,backup with
 | Exact,Exact=>Already | Missing,Exact | TwoBehind,Exact=>Restore Primary
 | Exact,Missing=>Restore Backup | _,_=>Refuse end.
Definition program dest := on_copy dest ++ [(other dest,Readback)].
Theorem choose_exact p b d : choose p b=Restore d <->
 (d=Primary /\ b=Exact /\ (p=Missing \/ p=TwoBehind)) \/ (d=Backup /\ p=Exact /\ b=Missing).
Proof. destruct p,b,d;cbn;intuition congruence. Qed.
Lemma already_exact p b : choose p b=Already <-> p=Exact /\ b=Exact.
Proof. destruct p,b;cbn;intuition congruence. Qed.
Theorem only_destination_written dest c : In (c,Write) (program dest) <-> c=dest.
Proof. destruct dest,c;cbn;intuition congruence. Qed.
Theorem cut_refines d g dest t po bo : let s:=stopped (program dest) t in
 let o:=survival (at_copy s dest) (match dest with Primary=>po|Backup=>bo end) in
 forall p c,image d g s po bo p c=repair d g dest o p c.
Proof. destruct dest,t as [n|n|];try counters n;cbv zeta;intros p c;unfold image,repair,replace;destruct (Bool.eqb p (Nat.odd g)),c;reflexivity. Qed.
Theorem interruption_keeps_tip d g dest t po bo : candidate (d (Nat.odd g))=Some g -> d (Nat.odd g) (other dest)=Valid g ->
 select (image d g (stopped (program dest) t) po bo)=select d.
Proof. intros C S;rewrite (select_extensional _ _ (cut_refines d g dest t po bo));now apply interrupted_repair_preserves_selection. Qed.
(* Actual post-write observations on a quiescent medium. The source cannot
   be certified by its pre-repair read when a write corrupts both sectors. *)
Definition confirmed {A} (eqd:forall x y:A,{x=y}+{x<>y}) (expected:A) read d := forallb (fun cmd=>match read (fst cmd) with Some bytes=>if eqd bytes expected then true else false |None=>false end) (skipn 2 (program d)).
Theorem confirmed_exact {A} eqd (expected:A) read dest : confirmed eqd expected read dest=true <-> forall c,read c=Some expected.
Proof. assert (One:forall c,(match read c with Some bytes=>if eqd bytes expected then true else false |None=>false end)=true <-> read c=Some expected) by (intro c;destruct (read c) as [b|];try destruct (eqd b expected);intuition congruence).
 destruct dest;cbn [confirmed program on_copy one map app skipn other forallb fst];rewrite Bool.andb_true_r,Bool.andb_true_iff,!One;split;[intros [P B] [];assumption|auto|intros [B P] [];assumption|auto]. Qed.
