(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Section Submission.
Variable outcome fingerprint : Type.
Variable materialize : outcome -> fingerprint.
Definition admitted full valid has_id := negb full && valid && has_id.
Definition eager full valid has_id staged :=
  if admitted full valid has_id then Some (materialize staged) else None.
Definition lazy_submission full valid has_id staged :=
  if admitted full valid has_id
  then (Some (materialize staged), true)
  else (None, false).

Theorem same_published_item full valid has_id staged :
  fst (lazy_submission full valid has_id staged) = eager full valid has_id staged.
Proof. unfold lazy_submission, eager. destruct (admitted full valid has_id); reflexivity. Qed.

Theorem refused_item_never_hashes full valid has_id staged :
  admitted full valid has_id = false ->
  lazy_submission full valid has_id staged = (None, false).
Proof. unfold lazy_submission. now intros ->. Qed.
End Submission.
Print Assumptions same_published_item.
Print Assumptions refused_item_never_hashes.
