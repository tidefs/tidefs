(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool List Lia.
Import ListNotations.

Record work := { reads : nat; bytes : nat }.
Definition add x y := {| reads := reads x + reads y; bytes := bytes x + bytes y |}.
Definition within used limit := reads used <= reads limit /\ bytes used <= bytes limit.

(* The adapter supplies checked upper bounds on submissions and requested
   bytes, including framing. A retried or split submission must fit those
   bounds or not issue. This does not infer a bound from bytes returned. *)
Record quote := { probe : work; header : work; recheck : work }.
Definition reserved q := add (add (probe q) (header q)) (recheck q).

Inductive stop := AfterProbe | AfterHeader | AfterRecheck.
Definition issued_bound q stopped :=
  match stopped with
  | AfterProbe => probe q
  | AfterHeader => add (probe q) (header q)
  | AfterRecheck => reserved q
  end.

Lemma issued_bound_fits_reservation q stopped : within (issued_bound q stopped) (reserved q).
Proof. destruct stopped; unfold within, reserved, add; simpl; lia. Qed.

(* A trial reserves the whole control envelope before probing. Unused
   portions stay unavailable within this attempt. `body_slots` is the
   current class's remaining count; body issue uses its separate ledger. *)
Definition reserve_control body_slots left q : option work :=
  let cost := reserved q in
  if (0 <? body_slots) && (0 <? reads (probe q)) &&
     (reads cost <=? reads left) && (bytes cost <=? bytes left)
  then Some {| reads := reads left - reads cost; bytes := bytes left - bytes cost |}
  else None.

Theorem no_control_probe_when_body_count_exhausted left q :
  reserve_control 0 left q = None.
Proof. reflexivity. Qed.

Theorem final_recheck_must_fit_before_probe slots left q rest :
  reserve_control slots left q = Some rest ->
  0 < slots /\ 0 < reads (probe q) /\ add (reserved q) rest = left.
Proof.
  unfold reserve_control. destruct ((0 <? slots) && (0 <? reads (probe q)) &&
    (reads (reserved q) <=? reads left) && (bytes (reserved q) <=? bytes left))
    eqn:Room; [|discriminate].
  apply andb_true_iff in Room as [Room ByteRoom].
  apply andb_true_iff in Room as [Room ReadRoom].
  apply andb_true_iff in Room as [Slots ProbeRead].
  apply Nat.ltb_lt in Slots, ProbeRead. apply Nat.leb_le in ReadRoom, ByteRoom.
  intro Approved. injection Approved as <-. split; [exact Slots|]. split; [exact ProbeRead|].
  destruct left as [r b]. unfold add in *. simpl in *. f_equal; lia.
Qed.

(* A trace records only admitted operations, including admitted operations
   that stopped before the body or final receipt. Failure and collection
   are not events that can refill the counters. *)
Record operation := { body_slots : nat; estimate : quote; stopped : stop }.

Fixpoint charge_trace remaining trace : option work :=
  match trace with
  | [] => Some remaining
  | op :: tail =>
      match reserve_control (body_slots op) remaining (estimate op) with
      | Some next => charge_trace next tail
      | None => None
      end
  end.

Definition issued_trace_bound trace :=
  fold_right (fun op total => add (issued_bound (estimate op) (stopped op)) total)
    {| reads := 0; bytes := 0 |} trace.

Theorem control_trace_fits_even_when_probes_fail trace initial left :
  charge_trace initial trace = Some left ->
  within (add (issued_trace_bound trace) left) initial.
Proof.
  revert initial. induction trace as [|op tail IH]; intros initial Done.
  - simpl in Done. injection Done as <-. unfold within, add; simpl; lia.
  - simpl in Done. destruct (reserve_control (body_slots op) initial (estimate op))
      as [next|] eqn:Reserved; [|discriminate].
    apply final_recheck_must_fit_before_probe in Reserved as [_ [_ Paid]].
    specialize (IH next Done).
    pose proof (issued_bound_fits_reservation (estimate op) (stopped op)) as Bounded.
    rewrite <- Paid. unfold within, add in *. simpl in *. lia.
Qed.

Theorem failed_probes_cannot_make_admitted_attempts_unbounded trace initial left :
  charge_trace initial trace = Some left -> length trace + reads left <= reads initial.
Proof.
  revert initial. induction trace as [|op tail IH]; intros initial Done.
  - simpl in Done. now injection Done as <-.
  - simpl in Done. destruct (reserve_control (body_slots op) initial (estimate op))
      as [next|] eqn:Reserved; [|discriminate].
    apply final_recheck_must_fit_before_probe in Reserved as [_ [Positive Paid]].
    specialize (IH next Done). rewrite <- Paid.
    unfold reserved, add. simpl. lia.
Qed.

Definition fixture_quote :=
  {| probe := {| reads := 1; bytes := 5 |}; header := {| reads := 1; bytes := 1 |};
     recheck := {| reads := 1; bytes := 5 |} |}.
Definition one_envelope := {| reads := 3; bytes := 11 |}.

Example cannot_probe_using_credit_for_initial_receipt_only :
  reserve_control 1 {| reads := 1; bytes := 5 |} fixture_quote = None.
Proof. reflexivity. Qed.

Example failed_probe_does_not_fund_a_retry :
  charge_trace one_envelope
    [{| body_slots := 1; estimate := fixture_quote; stopped := AfterProbe |};
     {| body_slots := 1; estimate := fixture_quote; stopped := AfterRecheck |}] = None.
Proof. reflexivity. Qed.

Print Assumptions no_control_probe_when_body_count_exhausted.
Print Assumptions final_recheck_must_fit_before_probe.
Print Assumptions control_trace_fits_even_when_probes_fail.
Print Assumptions failed_probes_cannot_make_admitted_attempts_unbounded.
