(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One member's append budget. Receipts are charged even if the member
   stores no payload in this batch. The caller supplies conservative encoded
   record costs and excludes the containment reserve. This model does not
   prove placement completeness, record encoding, or media barriers. *)
Fixpoint spend (free : nat) (records : list nat) : option nat :=
  match records with
  | [] => Some free
  | cost :: rest => if cost <=? free then spend (free - cost) rest else None
  end.

Theorem admitted_member_batch_fits free receipts records remaining :
  spend free (receipts :: records) = Some remaining ->
  receipts + fold_right Nat.add 0 records + remaining = free.
Proof.
  assert (sound : forall xs f r, spend f xs = Some r ->
    fold_right Nat.add 0 xs + r = f).
  { induction xs as [|x xs IH]; intros f r H; simpl in *.
    - now inversion H.
    - destruct (x <=? f) eqn:E; try discriminate.
      apply Nat.leb_le in E. specialize (IH _ _ H). lia. }
  exact (sound (receipts :: records) free remaining).
Qed.

Theorem receipt_authority_pays_without_a_payload free receipts remaining :
  spend free [receipts] = Some remaining -> receipts + remaining = free.
Proof. intro H. pose proof (admitted_member_batch_fits free receipts [] remaining H).
  simpl in *. lia.
Qed.
