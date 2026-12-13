(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One funded allowance in indivisible charge units. A worker can consume
   its idle credit without touching the bank. Busy includes every pin,
   promised completion and unconfirmed return. Only terminal releases enter
   give_back. The caller serializes transfers and checks lease identity. *)
Record account := Local { busy : nat; idle : nat; allowance : nat }.
Definition held a := busy a + idle a.
Definition fits a := idle a <= allowance a.

Definition take bank a n :=
  if n <=? idle a then
    Some (bank, Local (busy a + n) (idle a - n) (allowance a))
  else if n - idle a <=? bank then
    let room := bank - (n - idle a) in
    let refill := Nat.min (allowance a) room in
    Some (room - refill, Local (busy a + n) refill (allowance a))
  else None.

Theorem exact_refusal bank a n :
  take bank a n = None <-> bank + idle a < n.
Proof.
  unfold take. destruct (n <=? idle a) eqn:L.
  - apply Nat.leb_le in L. split; [discriminate|lia].
  - destruct (n - idle a <=? bank) eqn:B.
    + apply Nat.leb_le in B. split; [discriminate|lia].
    + apply Nat.leb_gt in B. split; [lia|reflexivity].
Qed.

Theorem take_preserves_credit bank a n bank' b :
  fits a -> take bank a n = Some (bank', b) ->
  fits b /\ busy b = busy a + n /\ allowance b = allowance a /\
  bank' + held b = bank + held a.
Proof.
  unfold take, fits, held. intros F. destruct (n <=? idle a) eqn:L.
  - apply Nat.leb_le in L. intro E. inversion E; subst. simpl. lia.
  - apply Nat.leb_gt in L. destruct (n - idle a <=? bank) eqn:B; [|discriminate].
    apply Nat.leb_le in B. intro E. inversion E; subst. simpl. lia.
Qed.

(* Use n = 0 to trim idle credit before reducing a worker's allowance. *)
Definition give_back bank a n cap :=
  let spare := idle a + n in
  let keep := Nat.min cap spare in
  (bank + (spare - keep), Local (busy a - n) keep cap).

Theorem release_or_trim bank a n cap :
  n <= busy a -> let '(bank', b) := give_back bank a n cap in
  fits b /\ busy b + n = busy a /\ allowance b = cap /\
  bank' + held b = bank + held a.
Proof. unfold give_back, fits, held. simpl. lia. Qed.

Fixpoint total (f : account -> nat) xs :=
  match xs with [] => 0 | a :: rest => f a + total f rest end.

Theorem idle_bound peers slack :
  Forall fits peers -> total allowance peers <= slack -> total idle peers <= slack.
Proof.
  intro F. assert (B : total idle peers <= total allowance peers).
  { induction F as [|a rest A _ IH]; simpl; unfold fits in *; lia. }
  lia.
Qed.

(* If idle peers alone prevent a fit, returning their balances suffices.
   This is a fixed snapshot, not a promise that every peer can surrender. *)
Theorem stranded_credit bank a n peers slack :
  Forall fits peers -> total allowance peers <= slack ->
  take bank a n = None -> n <= bank + idle a + total idle peers ->
  0 < n - (bank + idle a) <= slack /\
  take (bank + total idle peers) a n <> None.
Proof.
  intros F S R N. pose proof (idle_bound _ _ F S).
  apply exact_refusal in R. split; [lia|]. intro E. apply exact_refusal in E. lia.
Qed.

Example no_need_to_fund_a_whole_refill :
  take 1 (Local 0 0 8) 1 = Some (0, Local 1 0 8).
Proof. reflexivity. Qed.

Print Assumptions take_preserves_credit.
Print Assumptions release_or_trim.
Print Assumptions stranded_credit.

(* One Pool-local permit for serial work before owner admission. A miss
   does not reserve anything; the request continues on the owner path. *)
Definition try_early_serial (held : bool) : bool * bool :=
  if held then (true, false) else (true, true).

Theorem early_serial_has_one_holder held :
  snd (try_early_serial held) = true -> held = false /\
  snd (try_early_serial (fst (try_early_serial held))) = false.
Proof. now destruct held. Qed.

(* The outcome of the try-lock decides the route before owner acquisition.
   Reaching the owner must not convert a missed permit into detached work. *)
Definition serial_pack_detached (offered : bool * bool) : bool := snd offered.

Theorem early_serial_miss_stays_guarded held :
  snd (try_early_serial held) = false ->
  serial_pack_detached (try_early_serial held) = false.
Proof. exact (fun H => H). Qed.

(* Owning the Pool permits guarded packing, not a second detached pack.
   The same permit decision applies before or after owner admission. *)
Definition serial_pack_route (owner permit : bool) : option bool :=
  if permit then Some true else if owner then Some false else None.

Theorem serial_owner_cannot_bypass_held_permit owner :
  serial_pack_route owner (snd (try_early_serial true)) <> Some true.
Proof. now destruct owner. Qed.

(* The pin funds the map-backed path, not a serial pack after failure.
   Once the walk declines, only a successful serial permit funds packing. *)
Definition pack_after_map_walk (verified owner permit : bool) : option bool :=
  if verified then Some true else serial_pack_route owner permit.

Theorem failed_map_walk_needs_serial_permit owner permit :
  pack_after_map_walk false owner permit = Some true -> permit = true.
Proof. now destruct owner, permit. Qed.

(* One coordinate of a shared host budget, after idle recall. The head is
   ready except for credit. Later work must pass every coordinate together.
   Returns are actual releases, not timeouts or expected completions. *)
Module ReadyHead.
Definition spare (need free : nat) := free - need.

(* The largest permissible charge preserves exactly the progress made
   towards funding the head, including when that progress is zero. *)
Theorem bypass_exact need free cost :
  cost <= spare need free <->
  cost <= free /\ need - (free - cost) = need - free.
Proof. unfold spare. lia. Qed.

(* Each step accounts for a return followed by one later admission. Either
   can be zero. A head grant, repricing or cancellation ends this trace. *)
Fixpoint run (need free : nat) (steps : list (nat * nat)) : option nat :=
  match steps with
  | [] => Some free
  | (released, cost) :: rest =>
      let available := free + released in
      if cost <=? spare need available
      then run need (available - cost) rest else None
  end.

Definition returned (steps : list (nat * nat)) := fold_right Nat.add 0 (map fst steps).

Theorem same_shortfall need free steps final :
  run need free steps = Some final ->
  need - final = need - (free + returned steps).
Proof.
  revert free. induction steps as [|[released cost] rest IH]; intros free E.
  - simpl in E. inversion E. unfold returned. simpl. lia.
  - simpl in E. destruct (cost <=? spare need (free + released)) eqn:B;
      [|discriminate].
    apply Nat.leb_le, bypass_exact in B. apply IH in E.
    unfold returned in *. simpl. lia.
Qed.

Corollary funded_exact need free steps final :
  run need free steps = Some final ->
  (need <= final <-> need <= free + returned steps).
Proof. intro E. apply same_shortfall in E. lia. Qed.

Example protect_a_partial_return : run 3 1 [(1, 1)] = None.
Proof. reflexivity. Qed.
Example spend_only_excess : run 3 1 [(1, 0); (2, 1)] = Some 3.
Proof. reflexivity. Qed.
End ReadyHead.

Print Assumptions ReadyHead.bypass_exact.
Print Assumptions ReadyHead.same_shortfall.
Print Assumptions ReadyHead.funded_exact.
