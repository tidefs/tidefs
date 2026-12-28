(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

Inductive first_frame := RefusedEmpty | RefusedWithRights | Endpoint | Disconnected.
Definition may_reoffer (accepted : nat) (frame : first_frame) (closed : bool) :=
  match accepted, frame with O, RefusedEmpty => closed | _, _ => false end.

Theorem no_partial_reoffer n frame closed : may_reoffer (S n) frame closed = false.
Proof. reflexivity. Qed.

Theorem refusal_requires_no_rights_and_complete_boundary n frame closed :
  may_reoffer n frame closed = true -> n = 0 /\ frame = RefusedEmpty /\ closed = true.
Proof. destruct n, frame, closed; simpl; intuition discriminate. Qed.

Definition occupied (client provider : bool) := client || provider.
Theorem final_descriptor_lives_until_last_end client provider :
  occupied client provider = false <-> client = false /\ provider = false.
Proof. destruct client, provider; simpl; intuition discriminate. Qed.

Definition units (width : nat) := if width <=? 5 then 2 else 3.
Definition final_rights width := 1 + units width.
Theorem final_message_fits_four_rights width : 1 <= width <= 8 -> final_rights width <= 4.
Proof. intros _. unfold final_rights, units. destruct (width <=? 5); lia. Qed.

Print Assumptions no_partial_reoffer.
Print Assumptions refusal_requires_no_rights_and_complete_boundary.
Print Assumptions final_descriptor_lives_until_last_end.
Print Assumptions final_message_fits_four_rights.
