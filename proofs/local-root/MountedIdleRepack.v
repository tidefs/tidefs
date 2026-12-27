(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The management caller owns no Pool lock while it moves bytes. The
   original authority, payment and *receipt* (not just content) have to
   survive until the store's separate publication check. *)
Record Stamp := Bound { import_id : nat; ticket : nat; roster : nat;
    epoch : nat; receipt : nat; root_digest : nat; runtime_generation : nat;
    raw_start : nat; workspace : nat }.
Definition identical (a b : Stamp) : {a=b} + {a<>b}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Inductive Phase := Reading | Debited | Copied | Verified | Lost.
Inductive Choice := Keep | Switch | Fence.
Definition settle (base live : Stamp) (work : Phase) (new_claims : nat) (old_pins : nat) :=
  match work with
  | Reading => Keep
  | Lost => Fence
  | Debited | Copied => Keep
  | Verified => if identical base live then
                  if (new_claims =? 0) && (old_pins =? 0) then Switch else Fence
                else Fence
  end.
Theorem exact_membership base live work claims pins :
  settle base live work claims pins = Switch ->
  base = live /\ work = Verified /\ claims = 0 /\ pins = 0.
Proof.
  destruct work; cbn; try discriminate.
  destruct (identical base live); try discriminate.
  destruct claims, pins; cbn; try discriminate. auto.
Qed.
Theorem repeated_bytes_not_authority base live claims pins :
  root_digest base = root_digest live -> receipt base <> receipt live ->
  settle base live Verified claims pins = Fence.
Proof. intros. cbn. destruct (identical base live); congruence. Qed.
Theorem copy_alone base live claims pins : settle base live Copied claims pins = Keep.
Proof. reflexivity. Qed.
Theorem no_lost_retry base live claims pins : settle base live Lost claims pins = Fence.
Proof. reflexivity. Qed.
Print Assumptions exact_membership.
Print Assumptions repeated_bytes_not_authority.
Print Assumptions copy_alone.
Print Assumptions no_lost_retry.
