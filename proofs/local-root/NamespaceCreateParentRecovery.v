(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List.
Import ListNotations.

(* The caller has already validated the parent and child identities. A fresh
   binding has been inserted and count is its resulting directory size.
   The producer records the exact parent time before it stages the intent.
   The model abstracts the representable Rust fields and durable log order. *)
Record parent := Parent {
  count : nat;
  revision : nat;
  data_version : nat;
  metadata_version : nat;
  changed_at : nat
}.
Record create := Create { resulting_count : nat; tick : nat; recorded_time : nat }.

Definition produce (p : parent) (n generation now : nat) : create :=
  Create n generation (Nat.max now (S (changed_at p))).

Definition apply_create (revision_limit : nat) (p : parent) (event : create) : parent :=
  Parent (resulting_count event) (Nat.min revision_limit (S (revision p)))
         (tick event) (tick event) (recorded_time event).

Definition recover (limit : nat) (already_present : bool) (p : parent)
                   (event : create) : parent :=
  if already_present then p else apply_create limit p event.

Theorem recovered_fresh_create_uses_live_transition : forall limit p n tick now,
  recover limit false p (produce p n tick now) =
  Parent n (Nat.min limit (S (revision p))) tick tick (Nat.max now (S (changed_at p))).
Proof. reflexivity. Qed.

Theorem duplicate_preserves_the_evolved_directory : forall limit evolved event,
  recover limit true evolved event = evolved.
Proof. reflexivity. Qed.

Fixpoint recover_prefix (limit : nat) (p : parent) (events : list create) : parent :=
  match events with
  | [] => p
  | event :: tail => recover_prefix limit (recover limit false p event) tail
  end.

Theorem recovery_preserves_the_last_create_time : forall limit events p last,
  changed_at (recover_prefix limit p (events ++ [last])) = recorded_time last.
Proof.
  intros limit events. induction events as [|event tail IH]; intros p last; simpl.
  - reflexivity.
  - apply IH.
Qed.
