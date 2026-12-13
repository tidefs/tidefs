(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The first lookup is on the retained read-only roster. Writer activation
   needs custody and a typed source. Recovery cannot replace that source
   with a different dataset at the same path. *)
Definition activate_writer (has_claim typed_source : bool) :=
  has_claim && typed_source.

Definition may_rename (has_claim typed_source recovered_same_source : bool) :=
  activate_writer has_claim typed_source && recovered_same_source.

Theorem no_writer_for_missing_or_wrong_kind has_claim :
  activate_writer has_claim false = false.
Proof. destruct has_claim; reflexivity. Qed.

Theorem rename_requires_the_same_claimed_source has_claim typed_source recovered_same_source :
  may_rename has_claim typed_source recovered_same_source = true ->
  has_claim = true /\ typed_source = true /\ recovered_same_source = true.
Proof. destruct has_claim, typed_source, recovered_same_source; cbn; intuition discriminate. Qed.

Print Assumptions no_writer_for_missing_or_wrong_kind.
Print Assumptions rename_requires_the_same_claimed_source.
