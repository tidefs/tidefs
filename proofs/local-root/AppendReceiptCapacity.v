(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One fresh object needs a receipt on every authority member, even when
   its payload is placed elsewhere. These are bytes above the existing
   containment reserve; the marker cost includes its own barrier. *)
Definition payable receipts (room_and_marker : nat * nat) :=
  let '(room, marker) := room_and_marker in marker + receipts <=? room.

Definition advertised receipts authorities payload_capacity :=
  if forallb (payable receipts) authorities then payload_capacity else 0.

Theorem no_append_capacity_without_receipt_authority receipts authorities
    payload_capacity room marker :
  In (room, marker) authorities -> room < marker + receipts ->
  advertised receipts authorities payload_capacity = 0.
Proof.
  intros Hmember Hshort. unfold advertised.
  destruct (forallb (payable receipts) authorities) eqn:E; [|reflexivity].
  rewrite forallb_forall in E. specialize (E _ Hmember).
  simpl in E. apply Nat.leb_le in E. lia.
Qed.

Theorem admitted_object_keeps_reserve total held marker receipts payload :
  held <= total -> marker + receipts + payload <= total - held ->
  held <= total - marker - receipts - payload.
Proof. lia. Qed.
