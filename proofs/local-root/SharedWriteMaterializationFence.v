(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* One verified request starts from a clean selected owner. Buffered or
   materialized bytes are not a durable root. The fault is before any
   selector write; a fault at the selector has a different contract. *)
Inductive phase := Clean | Buffered | Materialized | Fenced | Selected.
Inductive event := Admit | Materialize | Fault | Sync | Close | Teardown.

Definition step (p : phase) (e : event) : phase :=
  match p, e with
  | Clean, Admit => Buffered
  | Buffered, Materialize => Materialized
  | Buffered, Fault | Materialized, Fault => Fenced
  | Buffered, Sync | Buffered, Close | Buffered, Teardown
  | Materialized, Sync | Materialized, Close | Materialized, Teardown => Selected
  | _, _ => p
  end.

Definition run p es := fold_left step es p.
Definition recovered p (old new : list nat) :=
  match p with Selected => new | _ => old end.

Lemma fenced_absorbs es : run Fenced es = Fenced.
Proof. induction es as [|e es IH]; [reflexivity | destruct e; exact IH]. Qed.

Theorem before_materialization_retains_predecessor es old new :
  recovered (run Clean (Admit :: Fault :: es)) old new = old.
Proof. simpl. rewrite fenced_absorbs. reflexivity. Qed.

Theorem after_materialization_retains_predecessor es old new :
  recovered (run Clean (Admit :: Materialize :: Fault :: es)) old new = old.
Proof. simpl. rewrite fenced_absorbs. reflexivity. Qed.

Theorem materialization_needs_later_selection old new :
  recovered (run Clean [Admit; Materialize]) old new = old /\
  recovered (run Clean [Admit; Materialize; Sync]) old new = new.
Proof. split; reflexivity. Qed.

Print Assumptions before_materialization_retains_predecessor.
Print Assumptions after_materialization_retains_predecessor.
Print Assumptions materialization_needs_later_selection.
