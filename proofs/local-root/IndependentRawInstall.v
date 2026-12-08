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
