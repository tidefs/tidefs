(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* One already funded, settled direct pair, with the original canonical
   predecessor and exactly one pristine pending obsolete lifetime per
   member. A prepare completion includes that member's ordinary pending
   row, append and witness. The normal finish handoff remains authoritative. *)
Inductive phase := Unmoved | Enqueued | LeftPrepared | BothPrepared
                 | LeftSelected | BothSelected | HandoffFinished | Acknowledged | Fenced.

Definition success p :=
  match p with
  | Unmoved => Enqueued | Enqueued => LeftPrepared
  | LeftPrepared => BothPrepared | BothPrepared => LeftSelected
  | LeftSelected => BothSelected | BothSelected => HandoffFinished
  | HandoffFinished => Acknowledged | Acknowledged => Acknowledged
  | Fenced => Fenced
  end.

Definition advance p (exact : bool) := if exact then success p else Fenced.
Definition may_select p := match p with BothPrepared | LeftSelected => true | _ => false end.
Definition may_ack p := match p with Acknowledged => true | _ => false end.

Theorem no_selection_without_both_pending_rows :
  may_select Enqueued = false /\ may_select LeftPrepared = false /\
  may_select (advance (advance Enqueued true) true) = true.
Proof. repeat split; reflexivity. Qed.

Theorem selector_completion_does_not_acknowledge :
  may_ack (advance LeftSelected true) = false.
Proof. reflexivity. Qed.

Theorem sync_after_handoff_is_required :
  may_ack (advance BothSelected true) = false /\
  may_ack (advance (advance BothSelected true) true) = true.
Proof. split; reflexivity. Qed.

Theorem attempted_failure_has_no_retry p :
  advance (advance p false) true = Fenced /\ may_ack (advance p false) = false.
Proof. split; reflexivity. Qed.

(* Each exact completion includes continuity of the same Pool cut, choice
   and append span, a single authorized row for that member's old birth,
   full member sync, exact readback and queue adoption. *)
Inductive drain := SelectedPair | BoundPair | LeftJoined | BothJoined | Quarantined.
Definition collect_row (p : drain) (current durable : bool) :=
  if current && durable then
    match p with
    | BoundPair => LeftJoined | LeftJoined => BothJoined
    | _ => Quarantined
    end
  else Quarantined.
Definition joined (p : drain) := match p with BothJoined => true | _ => false end.

Theorem no_early_join : joined SelectedPair = false /\ joined BoundPair = false /\
  joined (collect_row BoundPair true true) = false.
Proof. repeat split; reflexivity. Qed.

Theorem exact_two_member_join (a b c d : bool) :
  joined (collect_row (collect_row BoundPair a b) c d) = true ->
  a = true /\ b = true /\ c = true /\ d = true.
Proof. destruct a, b, c, d; simpl; intros; try discriminate; repeat split; reflexivity. Qed.

Theorem failure_absorbs_late_completion p :
  collect_row (collect_row p true false) true true = Quarantined /\
  collect_row (collect_row p false true) true true = Quarantined.
Proof. split; reflexivity. Qed.
