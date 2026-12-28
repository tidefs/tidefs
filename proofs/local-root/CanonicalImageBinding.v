(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List.
Section Producer.
Variable Byte Digest : Type.
Variable checksum : list Byte -> list Byte.
Variable placement : list Byte -> Digest.
Definition image (body : list Byte) := body ++ checksum body.
Record Selection := { payload : list Byte; receipt : Digest;
                       bound : receipt = placement payload }.
Definition seal body := Build_Selection (image body) (placement (image body)) eq_refl.
Theorem placement_covers_trailer body :
  receipt (seal body) = placement (body ++ checksum body).
Proof. reflexivity. Qed.
Definition verified (row : Selection) (readback : list Byte) :=
  readback = payload row /\ placement readback = receipt row.
Theorem readback_still_necessary row other :
  other <> payload row -> ~ verified row other.
Proof. unfold verified. tauto. Qed.
Theorem same_image_for_all_roles body s : payload s = image body ->
  receipt s = receipt (seal body).
Proof. intro H. rewrite (bound s), H. reflexivity. Qed.
End Producer.
Print Assumptions placement_covers_trailer.
Print Assumptions readback_still_necessary.
Print Assumptions same_image_for_all_roles.
