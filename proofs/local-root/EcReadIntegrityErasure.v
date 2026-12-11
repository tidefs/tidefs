(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* Receipt authority and unique shard indices are checked before using the
   stripe. The model assumes correct classification of member errors and
   correct report of the whole reconstructed payload's digest. *)
Inductive observation := Verified | Unavailable | BodyChecksumError | Fatal.

Definition usable obs :=
  match obs with Verified => true | _ => false end.

Definition allowed ordinary obs :=
  match obs with
  | BodyChecksumError => ordinary
  | Fatal => false
  | _ => true
  end.

Definition permits_read ordinary k stripe digest_matches :=
  forallb (allowed ordinary) stripe && (k <=? length (filter usable stripe))
  && digest_matches.

Theorem ordinary_ignores_only_unusable_body_checksum k before after :
  permits_read true k (before ++ BodyChecksumError :: after)
  = permits_read true k (before ++ Unavailable :: after).
Proof. unfold permits_read. now repeat rewrite forallb_app, filter_app. Qed.

Theorem strict_or_repair_does_not_skip_checksum_error k before after digest_matches :
  permits_read false k (before ++ BodyChecksumError :: after) digest_matches = false.
Proof. unfold permits_read. rewrite forallb_app. simpl. now destruct (forallb (allowed false) before). Qed.

Theorem accepted_read_requires_verified_inputs k stripe digest_matches :
  permits_read true k stripe digest_matches = true ->
  k <= length (filter usable stripe) /\ digest_matches = true.
Proof.
  unfold permits_read. rewrite !andb_true_iff. intros [[_ Count] Digest].
  now apply Nat.leb_le in Count.
Qed.

Print Assumptions ordinary_ignores_only_unusable_body_checksum.
Print Assumptions strict_or_repair_does_not_skip_checksum_error.
Print Assumptions accepted_read_requires_verified_inputs.
