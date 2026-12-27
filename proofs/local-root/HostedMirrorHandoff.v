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

(* The registration contract is checked before lending either member.
   A capacity observation is on the held description, and includes the
   trailing stop, not just the payload. Unknown is never infinite. *)
Module Media.
Inductive kind := Regular | Block | Directory.
Definition admits (contract settled : bool) (left right : kind) :=
  contract && settled &&
  match left, right with Regular, Regular | Block, Block => true | _, _ => false end.

Theorem exact_members c s l r : admits c s l r = true ->
  c = true /\ s = true /\ l = r /\ l <> Directory.
Proof. unfold admits. destruct c, s, l, r; simpl; intros; try discriminate; repeat split; discriminate. Qed.

Definition finish p (capacity : option nat) stop current durable :=
  match capacity with
  | Some n => collect_row p (current && Nat.leb stop n) durable
  | None => Quarantined
  end.

Theorem no_unbounded_handoff p capacity stop current durable :
  joined (finish p capacity stop current durable) = true ->
  p = LeftJoined /\ current = true /\ durable = true /\
  exists n, capacity = Some n /\ Nat.leb stop n = true.
Proof.
  destruct capacity as [n|]; [|discriminate]. unfold finish.
  destruct (Nat.leb stop n) eqn:E, p, current, durable;
    simpl; intros; try discriminate; repeat split; exists n; auto.
Qed.

Theorem no_retry_on_unknown p stop current durable :
  collect_row (finish p None stop current durable) true true = Quarantined.
Proof. reflexivity. Qed.
Print Assumptions exact_members.
Print Assumptions no_unbounded_handoff.
Print Assumptions no_retry_on_unknown.
End Media.

(* Exclusive mirrored publication of a full filesystem checkpoint. A
   volatile prefix has contiguous identifiers from zero, no separate log,
   no head, selected prefix, entry or data payload to retire. Entry removal
   breaks continuity even when the remaining entries are all in memory.
   No append or trim is admitted between posting and exact rejoin. *)
Module VolatileMetadata.
Inductive debt := Memory | Replay | Payload | Changed.
Inductive action := Guard | Keep | Clear | Fence.
Definition route (pending : debt) (complete : bool) :=
  match pending with Memory => if complete then Keep else Guard | _ => Guard end.
Definition finish (issued now : debt) (posted current : nat) (phase : drain) :=
  match issued, now, phase with
  | Memory, Memory, BothJoined => if Nat.eqb posted current then Clear else Fence
  | _, _, _ => Fence
  end.
Theorem no_replay_shortcut d c : route d c = Keep -> d = Memory /\ c = true.
Proof. destruct d, c; simpl; intros; try discriminate; split; reflexivity. Qed.
Theorem no_early_clear d e a b cut : finish d e a b cut = Clear ->
  d = Memory /\ e = Memory /\ cut = BothJoined /\ Nat.eqb a b = true.
Proof.
  destruct d, e, cut; simpl; try discriminate.
  destruct (Nat.eqb a b); intros; try discriminate; repeat split; reflexivity.
Qed.
Theorem lost_handoff_retains_debt d e a b : finish d e a b Quarantined = Fence.
Proof. destruct d, e; reflexivity. Qed.
Print Assumptions no_replay_shortcut.
Print Assumptions no_early_clear.
Print Assumptions lost_handoff_retains_debt.
End VolatileMetadata.
