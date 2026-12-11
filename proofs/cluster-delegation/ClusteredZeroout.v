(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Operator boundary for a one-block Linux request. Payloads abstract as nat;
   exact replay of a committed volume is an input to Reopen, not proved here. *)
Inductive Sector := Left | Target | Right.
Definition Volume := Sector -> nat.
Inductive Operation := Discard | Zeroout.
Inductive Result := Unsupported | Unconfirmed | Acknowledged.
Definition zero_target (before : Volume) : Volume :=
  fun sector => match sector with Target => 0 | _ => before sector end.
Definition dispatch (op : Operation) (writable confirmed : bool) (old : Volume)
    : Result * Volume :=
  match op, writable, confirmed with
  | Discard, _, _ => (Unsupported, old)
  | Zeroout, true, true => (Acknowledged, zero_target old)
  | Zeroout, _, _ => (Unconfirmed, old)
  end.

Theorem unsupported_discard_does_not_change_volume : forall old writable confirmed,
    dispatch Discard writable confirmed old = (Unsupported, old).
Proof. reflexivity. Qed.

(* This only identifies what a success must mean. A refused write with a
   lost reply in the real protocol is not covered by the abstract state. *)
Theorem ack_requires_writable_commit : forall old writable confirmed now,
    dispatch Zeroout writable confirmed old = (Acknowledged, now) ->
    writable = true /\ confirmed = true.
Proof. intros. destruct writable, confirmed; simpl in *; try discriminate; auto. Qed.

Theorem exact_cold_zero_and_guards : forall old now cold,
    dispatch Zeroout true true old = (Acknowledged, now) ->
    (forall sector, cold sector = now sector) ->
    cold Left = old Left /\ cold Target = 0 /\ cold Right = old Right.
Proof. intros old now cold ack replay. inversion ack; subst now.
       rewrite (replay Left), (replay Target), (replay Right). repeat split. Qed.

Print Assumptions unsupported_discard_does_not_change_volume.
Print Assumptions ack_requires_writable_commit.
Print Assumptions exact_cold_zero_and_guards.
