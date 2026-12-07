(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.
(* A name maps to a live attachment incarnation. Mutex serialization and unique
   tokens while referenced are assumptions about the carrier, not modeled IO. *)
Definition active := nat -> option nat.
Definition assign (s:active) n (v:option nat) : active :=
  fun k => if Nat.eqb k n then v else s k.
Definition reserve (s:active) (closing:bool) n token : option active :=
  if closing then None else match s n with
  | Some _ => None | None => Some (assign s n (Some token)) end.
Definition finish (s:active) n token : active :=
  match s n with Some current => if current =? token then assign s n None else s
  | None => s end.
Lemma close_refuses s n t : reserve s true n t = None.
Proof. reflexivity. Qed.
Lemma named_admission s n t : reserve s false n t =
  match s n with None => Some (assign s n (Some t)) | Some _ => None end.
Proof. reflexivity. Qed.
Lemma release_only_incarnation s n t : finish s n t n =
  match s n with Some c => if c =? t then None else Some c | None => None end.
Proof. unfold finish. destruct (s n) as [c|] eqn:E; [destruct (c =? t)|];
 try exact E; unfold assign; now rewrite Nat.eqb_refl. Qed.
Lemma sibling_remains s n t k : k <> n -> finish s n t k = s k.
Proof. intro H. unfold finish. destruct (s n) as [c|]; [destruct (c =? t)|];
 try reflexivity. unfold assign. now rewrite (proj2 (Nat.eqb_neq k n) H). Qed.
Definition record_error (prior later:option nat) :=
 match prior with Some e => Some e | None => later end.
Lemma first_error_sticks e later : record_error (Some e) later = Some e.
Proof. reflexivity. Qed.
