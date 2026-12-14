(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* One Pool owner, two distinct inodes, and an initially selected root.
   Fault is injected after tail materialization but before selection.
   A successful sync is the only selector. This is not a crash model for
   interrupted selector writes, and it does not model deferred errors. *)
Inductive stage := Preparing | HeadStaged | BothStaged | HeadOnly | Fenced | Selected.
Inductive image := OldRoot | NewHead | NewPair.
Inductive event := StageHead | StageTail | RefuseTail | FaultTail | Sync | Close.
Definition state := (stage * image)%type.

Definition step (s : state) (e : event) : state :=
  match fst s, e with
  | Preparing, StageHead => (HeadStaged, snd s)
  | HeadStaged, StageTail => (BothStaged, snd s)
  | HeadStaged, RefuseTail => (HeadOnly, snd s)
  | BothStaged, FaultTail => (Fenced, snd s)
  | HeadStaged, Sync | HeadOnly, Sync => (Selected, NewHead)
  | BothStaged, Sync => (Selected, NewPair)
  | _, _ => s
  end.

Definition run s es := fold_left step es s.
Definition initial := (Preparing, OldRoot).

Lemma non_sync_preserves_root s e : e <> Sync -> snd (step s e) = snd s.
Proof. destruct s as [p r], p, e; cbn; intuition. Qed.

Theorem no_selection_without_sync s es :
  Forall (fun e => e <> Sync) es -> snd (run s es) = snd s.
Proof.
  intros H. revert s. induction H as [|e es He Hes IH]; intros s.
  - reflexivity.
  - simpl. rewrite IH. now apply non_sync_preserves_root.
Qed.

Theorem grouped_sync_selects_both :
  run initial [StageHead; StageTail; Sync] = (Selected, NewPair).
Proof. reflexivity. Qed.

Theorem clean_tail_refusal_allows_head_sync :
  run initial [StageHead; RefuseTail; Sync] = (Selected, NewHead).
Proof. reflexivity. Qed.

Lemma fence_sticks root es : run (Fenced, root) es = (Fenced, root).
Proof.
  induction es as [|e es IH]; [reflexivity|]. destruct e; exact IH.
Qed.

Theorem staged_tail_failure_preserves_old_root es :
  run initial ([StageHead; StageTail; FaultTail] ++ es) = (Fenced, OldRoot).
Proof. apply fence_sticks. Qed.

Print Assumptions no_selection_without_sync.
Print Assumptions grouped_sync_selects_both.
Print Assumptions clean_tail_refusal_allows_head_sync.
Print Assumptions staged_tail_failure_preserves_old_root.
