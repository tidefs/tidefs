(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One head publication. Model the common durable entry prefix as the minimum
   over recovery-eligible copies. The old head denotes a durable prefix. A
   failed storage write can leave a complete prefix, or no additional prefix;
   a failed head barrier may already have exposed the new head. The carrier
   must justify the stated prefix and atomic old/new head-read assumptions. *)
From Stdlib Require Import Arith.
Section Publication.
Variable old_head new_head : nat.
Hypothesis Extends : old_head <= new_head.
Inductive phase := Queued | EntriesDurable | Published | RefusedBeforeHead | RefusedAfterHead.
Inductive step : phase -> phase -> Prop :=
| SealPrefix : step Queued EntriesDurable
| PrefixFailure : step Queued RefusedBeforeHead
| PublishHead : step EntriesDurable Published
| HeadFailure : step EntriesDurable RefusedAfterHead.
Definition prefix p := match p with Queued | RefusedBeforeHead => old_head | _ => new_head end.
Inductive head_at_cut : phase -> nat -> Prop :=
| OldQueued : head_at_cut Queued old_head
| OldSealed : head_at_cut EntriesDurable old_head
| OldFailedPrefix : head_at_cut RefusedBeforeHead old_head
| OldFailedHead : head_at_cut RefusedAfterHead old_head
| NewFailedHead : head_at_cut RefusedAfterHead new_head
| NewPublished : head_at_cut Published new_head.
Theorem no_head_references_unsealed_entries : forall p h, head_at_cut p h -> h <= prefix p.
Proof. intros p h H; inversion H; subst; simpl; auto using Nat.le_refl. Qed.
Theorem acknowledgement_has_complete_prefix :
  forall p h, p = Published -> head_at_cut p h -> h = new_head /\ h = prefix p.
Proof. intros p h -> H; inversion H; subst; split; reflexivity. Qed.
Theorem failed_batch_owner_cannot_publish :
  forall p q, p = RefusedBeforeHead \/ p = RefusedAfterHead -> ~ step p q.
Proof. intros p q [E | E] H; subst p; inversion H. Qed.
End Publication.
Print Assumptions no_head_references_unsealed_entries.
Print Assumptions acknowledgement_has_complete_prefix.
Print Assumptions failed_batch_owner_cannot_publish.
