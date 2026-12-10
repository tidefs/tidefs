(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* Fields stand for the fixed-width bytes already supplied by the common
   record append. The framing preserves them but assigns a member address. *)
Record fingerprint := Fingerprint {
  logical_key : list nat;
  stored_key : list nat;
  payload_length : list nat;
  birth : list nat;
  checksum : list nat
}.
Record location := Location { fields : fingerprint; address : nat }.
Definition evidence domain f :=
  domain ++ logical_key f ++ stored_key f ++
  payload_length f ++ birth f ++ checksum f.
Definition placed f addr := Location f addr.
Definition lifetime_id {Digest} (hash : list nat -> Digest) domain loc :=
  hash (evidence domain (fields loc)).

Theorem same_append_fields_keep_preflight_identity
    Digest (hash : list nat -> Digest) domain f addr :
  lifetime_id hash domain (placed f 0) = lifetime_id hash domain (placed f addr).
Proof. reflexivity. Qed.

(* Collisions are refused; the model makes no assumption that hashes differ. *)
Definition insert {A} (same : A -> A -> bool) (row : A) (observed : option A) :=
  match observed with
  | None => Some (Some row)
  | Some existing => if same existing row then Some observed else None
  end.

Theorem reuse_identity_does_not_replace_a_conflict
    A (same : A -> A -> bool) row existing :
  same existing row = false -> insert same row (Some existing) = None.
Proof. intros H. cbn. now rewrite H. Qed.

Print Assumptions same_append_fields_keep_preflight_identity.
Print Assumptions reuse_identity_does_not_replace_a_conflict.
