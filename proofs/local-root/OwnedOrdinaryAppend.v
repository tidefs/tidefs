(* Only the current owner can consume a transfer. Its success is not a seal. *)
From Stdlib Require Import Bool.

Inductive Phase := Staged | Posted | Transferred | Verified | Fenced.
Inductive Step : Phase -> Phase -> Prop :=
| Post : Step Staged Posted
| AcceptTransfer : forall exact terminal, exact && terminal = true -> Step Posted Transferred
| FailTransfer : Step Posted Fenced
| Seal : forall barrier readback, barrier && readback = true -> Step Transferred Verified
| FailSeal : Step Transferred Fenced.

Theorem no_transfer_ack_is_a_seal : forall p, Step Posted p -> p <> Verified.
Proof. intros p H; inversion H; discriminate. Qed.

Theorem verified_requires_transferred : forall p, Step p Verified -> p = Transferred.
Proof. intros p H; now inversion H. Qed.

Theorem no_inline_retry : forall p, ~ Step Fenced p.
Proof. intros p H; inversion H. Qed.
