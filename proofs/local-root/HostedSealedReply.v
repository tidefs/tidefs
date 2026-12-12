(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Abstract the immutable fd and the existing post-collection checks.
   Linux seal and mapping semantics are premises, not proved here. *)
Definition map_admitted terminal sealed exact_length := terminal && sealed && exact_length.
Definition may_reply terminal sealed exact_length verified current :=
  map_admitted terminal sealed exact_length && verified && current.

Theorem no_map_before_terminal_status : forall sealed length,
  map_admitted false sealed length = false.
Proof. reflexivity. Qed.

Theorem no_reply_for_unsealed_or_wrong_sized_output : forall terminal sealed length verified current,
  sealed && length = false -> may_reply terminal sealed length verified current = false.
Proof. destruct terminal, sealed, length, verified, current; cbv [may_reply map_admitted andb]; congruence. Qed.

Theorem mapped_reply_still_needs_verification_and_authority : forall terminal sealed length verified current,
  may_reply terminal sealed length verified current = true -> verified = true /\ current = true.
Proof. destruct terminal, sealed, length, verified, current; cbv [may_reply map_admitted andb]; intuition congruence. Qed.

Print Assumptions no_map_before_terminal_status.
Print Assumptions no_reply_for_unsealed_or_wrong_sized_output.
Print Assumptions mapped_reply_still_needs_verification_and_authority.
