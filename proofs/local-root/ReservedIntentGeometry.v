(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

(* The member header binds one fixed tail reservation. The Store's ordinary
   admission checks the entire extent, including any terminal bytes. The old
   decoder checks only its exact supported version and can never select v3. *)
Definition interval lo hi p := lo <= p < hi.
Definition ordinary_write data_start arena_start offset bytes terminal :=
  data_start <= offset /\ offset + bytes + terminal <= arena_start.
Definition arena_member (geometry_end backup_label_start : nat) :=
  geometry_end = backup_label_start.

Theorem ordinary_admission_cannot_touch_intent data_start arena_start arena_end offset bytes terminal p :
  ordinary_write data_start arena_start offset bytes terminal ->
  interval offset (offset + bytes + terminal) p ->
  ~ interval arena_start arena_end p.
Proof. unfold ordinary_write, interval. lia. Qed.

Theorem intent_and_backup_label_do_not_overlap arena_start arena_end backup_label_start member_end p :
  arena_member arena_end backup_label_start ->
  interval arena_start arena_end p -> ~ interval backup_label_start member_end p.
Proof. unfold arena_member, interval. lia. Qed.

Theorem changed_capacity_cannot_relocate_the_arena arena_end old_label new_label :
  arena_member arena_end old_label -> new_label <> old_label ->
  ~ arena_member arena_end new_label.
Proof. unfold arena_member. congruence. Qed.

Definition v2_accepts version := version =? 2.
Theorem old_member_decoder_refuses_reserved_geometry : v2_accepts 3 = false.
Proof. reflexivity. Qed.

Print Assumptions ordinary_admission_cannot_touch_intent.
Print Assumptions intent_and_backup_label_do_not_overlap.
Print Assumptions changed_capacity_cannot_relocate_the_arena.

(* This is an admission model, not an ordering or device-atomicity model.
   [agrees] includes verified label seals, identities, and fixed geometry. *)
Definition accepts_reserved mounted v3 primary backup agrees :=
  mounted && v3 && primary && backup && agrees.

Theorem no_incomplete_reserved_mount mounted v3 primary backup agrees :
  accepts_reserved mounted v3 primary backup agrees = true ->
  mounted = true /\ v3 = true /\ primary = true /\ backup = true /\ agrees = true.
Proof. destruct mounted, v3, primary, backup, agrees; simpl; intuition congruence. Qed.

Print Assumptions no_incomplete_reserved_mount.
