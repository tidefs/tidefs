(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive owner := live | selecting | uncertain | repair_only | lease_lost | read_only.
Inductive request := register_writable | truncate_on_open | mutate.
Definition admits state op :=
  match state, op with
  | live, _ | selecting, register_writable => true
  | _, _ => false
  end.

Theorem selection_allows_registration_not_mutation op :
  admits selecting op = true <-> op = register_writable.
Proof. destruct op; split; intros; auto; discriminate. Qed.

Theorem authority_loss_fences_even_registration state op :
  (state = uncertain \/ state = repair_only \/ state = lease_lost \/ state = read_only) ->
  admits state op = false.
Proof. intros [-> | [-> | [-> | ->]]]; destruct op; reflexivity. Qed.

Print Assumptions selection_allows_registration_not_mutation.
Print Assumptions authority_loss_fences_even_registration.
