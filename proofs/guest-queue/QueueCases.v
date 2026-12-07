(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List.
From TideGuest Require Import QueueLifetime.
Import ListNotations.

Fixpoint replay limit slots q log := match log with
| [] => Some q
| ev::tail => match eval limit slots q ev with
              | Some next => replay limit slots next tail | None => None end
end.
Theorem replay_exact limit slots q log last :
  replay limit slots q log = Some last <-> path limit slots q log last.
Proof.
  revert q; induction log as [|ev rest IH]; intros q; cbn.
  - split; [intros E; inversion E; constructor|intros H; inversion H; reflexivity].
  - split.
    + destruct (eval limit slots q ev) eqn:E; try discriminate.
      intros R; econstructor; [apply eval_exact; exact E|apply IH; exact R].
    + intro H; inversion H; subst. match goal with
        L : legal _ _ _ _ _ |- _ => apply eval_exact in L; rewrite L end.
      apply IH; assumption.
Qed.

Definition old := T 1 1 0.
Definition second := T 1 2 0.
Definition rebound := T 2 1 0.
Definition start := [Bind; Admit 0].
Definition drain := start ++ [Stop; Touch old StoreStatus; Finish old PublishUsed; AckStop].
Definition reissue := start ++ [Finish old PublishUsed; Admit 0].
Example stop_is_not_ack : replay 2 1 initial (start ++ [Stop; AckStop]) = None.
Proof. reflexivity. Qed.
Example draining_retains_mapping : replay 2 1 initial drain = Some (Q 1 1 Unbound).
Proof. reflexivity. Qed.
Example same_head_new_admission : replay 2 1 initial (reissue ++ [Finish second Cancel]) = Some (Q 1 2 Ready).
Proof. reflexivity. Qed.
Example same_binding_old_completion : replay 2 1 initial (reissue ++ [Finish old PublishUsed]) = None.
Proof. reflexivity. Qed.
Example reused_head_new_binding : replay 2 1 initial (drain ++ start ++ [Touch rebound CopyToGuest]) = Some (Q 2 1 (Serving 0)).
Proof. reflexivity. Qed.
Example old_copy_after_rebind : replay 2 1 initial (drain ++ start ++ [Touch old CopyToGuest]) = None.
Proof. reflexivity. Qed.
Example epoch_exhausted : replay 1 1 initial (drain ++ [Bind]) = None.
Proof. reflexivity. Qed.
Example serial_exhausted : replay 1 1 initial reissue = None.
Proof. reflexivity. Qed.
Example head_limit : replay 2 1 initial [Bind; Admit 1] = None.
Proof. reflexivity. Qed.
