(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

Definition contains first end_ byte := first <= byte /\ byte < end_.

Theorem positioned_installs_cannot_touch_each_other a a_end b b_end byte :
  a_end <= b -> ~ (contains a a_end byte /\ contains b b_end byte).
Proof. unfold contains. lia. Qed.

(* Inventory-only records carry epoch zero; require a selected inventory
   before installing them where serial appends can later reach. The current
   ordinary append reader only accepts its own nonzero epoch. *)
Definition accepts current_epoch record_epoch next birth :=
  (current_epoch =? record_epoch) && (next =? birth).

Theorem an_inventory_only_install_cannot_extend_the_replay_tail epoch next birth :
  epoch <> 0 -> accepts epoch 0 next birth = false.
Proof. destruct epoch; [contradiction | reflexivity]. Qed.

(* Without the selected checkpoint, epoch zero is not a discriminator. *)
Example pre_inventory_work_is_not_safe_at_the_replay_tail :
  accepts 0 0 7 7 = true.
Proof. reflexivity. Qed.

Print Assumptions positioned_installs_cannot_touch_each_other.
Print Assumptions an_inventory_only_install_cannot_extend_the_replay_tail.

(* The install records the digest of the complete intended frame. The
   readback verifier returns a digest only for a valid complete frame at
   the reserved address. Both refer to the same live reservation; a hash
   collision and an I/O provider lying about a completed barrier are outside
   the model. *)
Section Readback.
  Context {Frame : Type}.
  Variable digest : Frame -> nat.
  Variable no_collision : forall a b, digest a = digest b -> a = b.

  Definition verifies (barrier : bool) (intended : Frame) (observed : option Frame) :=
    match observed with
    | Some frame => barrier && (digest intended =? digest frame)
    | None => false
    end.

  Theorem verified_install_is_the_frame_written_after_the_barrier barrier intended observed :
    verifies barrier intended observed = true -> barrier = true /\ observed = Some intended.
  Proof.
    destruct observed as [frame|]; simpl; [|discriminate].
    rewrite andb_true_iff, Nat.eqb_eq. intros [B Same].
    apply no_collision in Same. now subst.
  Qed.
End Readback.

Print Assumptions verified_install_is_the_frame_written_after_the_barrier.
