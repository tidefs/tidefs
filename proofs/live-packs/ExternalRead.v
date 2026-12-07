(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Strings.String.
Import ListNotations.
Inductive requirement := Version4 | OutsideArena | VolumeData.
Definition checks := [Version4;OutsideArena;VolumeData].
Definition selected v4 ext data := forallb (fun c=>match c with
 | Version4=>v4 | OutsideArena=>ext | VolumeData=>data end) checks.
Lemma selection_exact v e d : selected v e d=true <-> v=true /\ e=true /\ d=true.
Proof. unfold selected,checks;simpl;rewrite andb_true_r,!andb_true_iff;tauto. Qed.
(* For an allocated mapping, None is an error, never a successful hole read.
   Identity comparison abstracts full canonical verification, including length. *)
Definition read (which:bool) (expected:nat) (local pack:option nat) :=
 match (if which then pack else local) with None=>None | Some n=>
 if Nat.eqb n expected then Some n else None end.
Theorem external_independent k l : read true k l (Some k)=Some k /\
 read true k l None=None /\ forall n,n<>k -> read true k l (Some n)=None.
Proof. unfold read;rewrite Nat.eqb_refl;repeat split;intros n N;apply Nat.eqb_neq in N;now rewrite N. Qed.
Local Open Scope string_scope.
Definition name c:=match c with Version4=>"v4"|OutsideArena=>"external"|VolumeData=>"volume_data" end.
Redirect "external_read" Eval vm_compute in (concat " && " (map name checks)).
