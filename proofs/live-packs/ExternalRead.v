(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Strings.String.
Import ListNotations.
Inductive requirement := PackFormat | InSlotRange | VolumeData.
Definition checks := [PackFormat;InSlotRange;VolumeData].
Definition selected pack_format ext data := forallb (fun c=>match c with
 | PackFormat=>pack_format | InSlotRange=>ext | VolumeData=>data end) checks.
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
Definition name c:=match c with PackFormat=>"pack_format"|InSlotRange=>"external"|VolumeData=>"volume_data" end.
Redirect "external_read" Eval vm_compute in (concat " && " (map name checks)).

(* An explicit external writer must pin the selected root. The existing
   takeover verifier then compares that pin and walks both retained roots.
   Supplying a digest alone grants neither ownership nor a space grant. *)
Inductive admission_atom := NoPack | HasPin.
Definition options := [NoPack; HasPin].
Definition accepts named pinned := existsb (fun a=>match a with
 | NoPack=>negb named | HasPin=>pinned end) options.
Lemma pin_required n p : accepts n p=true <-> (n=true -> p=true).
Proof. destruct n,p;simpl;intuition discriminate. Qed.
Definition expr a := match a with NoPack=>"!named" | HasPin=>"pinned" end.
Redirect "pack_takeover" Eval vm_compute in (concat " || " (map expr options)).
(* The retained inode is immutable. A foreground write changes only its own
   logical mapping and member slots. Even replacing all member bytes cannot
   substitute for a carried external row, or rescue lost external custody. *)
Definition update_map (atq:nat) (before:nat->bool) q :=
 if Nat.eqb q atq then false else before q.
Theorem carry_external_until_overwrite q atq before k fresh :
 q<>atq -> before q=true ->
 read (update_map atq before q) k fresh (Some k)=Some k /\
 read (update_map atq before q) k fresh None=None.
Proof. intros N H. unfold update_map;apply Nat.eqb_neq in N;rewrite N,H.
 destruct (external_independent k fresh) as [A [B _]];auto. Qed.

(* Shared admission of an authoritative volume at a pinned cold root. The
   kernel export receives the read-only view only after existing member
   selection verifies the retained graph through the held sealed inode.
   These inputs abstract the two locks, root comparison and entire walk;
   they do not prove Linux locking, fs-verity, or any disk-reading code. *)
Definition shared_external_admission member_lock pack_lock exact_root verified_walk :=
  member_lock && pack_lock && exact_root && verified_walk.
Lemma shared_external_admission_exact m p r v :
  shared_external_admission m p r v = true <->
  m = true /\ p = true /\ r = true /\ v = true.
Proof. unfold shared_external_admission; rewrite !andb_true_iff; tauto. Qed.

Theorem admitted_external_read_is_bound m p r v k member pack :
  shared_external_admission m p r v = true ->
  read true k member pack = Some k ->
  m = true /\ p = true /\ r = true /\ v = true /\ pack = Some k.
Proof.
  rewrite shared_external_admission_exact. intros [M [P [R V]]] H.
  unfold read in H. destruct pack as [x|]; [|discriminate].
  destruct (Nat.eqb x k) eqn:E; [|discriminate].
  apply Nat.eqb_eq in E; subst. auto.
Qed.
Print Assumptions admitted_external_read_is_bound.
