(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat.

(* One already-admitted file in a clean exported singleton. The caller owns
   the member and the only writable view. [base] is the exact authenticated
   filesystem transaction and data generation. Treat each byte range as a
   value; offset, length, checksums and equality of encoded records must be
   established by the carrier. In particular, [UncertainHead] assumes the
   lower recoverer either sees the old/new head or refuses an invalid tail. *)
Section OneOverwrite.
Context {Image : Type}.
Variables base successor : Image.

Inductive Phase := Ready | Sealed | Visible | UncertainPrefix | UncertainHead.
Inductive Step : Phase -> Phase -> Prop :=
| SealDataAndEntry : Step Ready Sealed
| PublishHead : Step Sealed Visible
| PrefixError : Step Ready UncertainPrefix
| HeadError : Step Sealed UncertainHead.

Definition may_ack p := p = Visible.
Definition prefix_durable p := p = Sealed \/ p = Visible \/ p = UncertainHead.

Inductive HeadAtCut : Phase -> bool -> Prop :=
| EmptyAtStart : HeadAtCut Ready false
| EmptyAfterSeal : HeadAtCut Sealed false
| EmptyOnPrefixError : HeadAtCut UncertainPrefix false
| EmptyOnHeadError : HeadAtCut UncertainHead false
| FullOnHeadError : HeadAtCut UncertainHead true
| FullAtAck : HeadAtCut Visible true.

(* Only a head with the exact base generation, complete entry and intact
   payload can change the recovered image. An unreadable head is a refusal,
   not a fabricated old or zero-filled value. *)
Definition recover (head : option bool) (exact : bool) : option Image :=
  match head with
  | Some false => Some base
  | Some true => if exact then Some successor else None
  | None => None
  end.

Theorem no_published_head_without_sealed_prefix p :
  HeadAtCut p true -> prefix_durable p.
Proof. intros H. inversion H; subst; unfold prefix_durable; auto. Qed.

Theorem acknowledgement_cold_read p h :
  may_ack p -> HeadAtCut p h -> recover (Some h) true = Some successor.
Proof. unfold may_ack. intros -> H. inversion H. reflexivity. Qed.

Theorem cut_before_head_is_predecessor p h :
  ~ prefix_durable p -> HeadAtCut p h -> recover (Some h) true = Some base.
Proof.
  intros H Hcut. destruct h; [|reflexivity].
  exact (False_rect _ (H (no_published_head_without_sealed_prefix p Hcut))).
Qed.

Theorem failed_barrier_fences_the_mount (p q : Phase) :
  p = UncertainPrefix \/ p = UncertainHead -> ~ may_ack p /\ ~ Step p q.
Proof. intros [-> | ->]; split; unfold may_ack; intros H; inversion H. Qed.

Theorem invalid_head_or_selected_input_never_replays h exact :
  h = None \/ (h = Some true /\ exact = false) -> recover h exact = None.
Proof. intros [-> | [-> ->]]; reflexivity. Qed.

Theorem publication_never_repeats_before_recovery q : ~ Step Visible q.
Proof. intros H; inversion H. Qed.
End OneOverwrite.

Print Assumptions no_published_head_without_sealed_prefix.
Print Assumptions acknowledgement_cold_read.
Print Assumptions cut_before_head_is_predecessor.
Print Assumptions failed_barrier_fences_the_mount.
Print Assumptions invalid_head_or_selected_input_never_replays.
Print Assumptions publication_never_repeats_before_recovery.
