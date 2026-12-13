(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia.
Import ListNotations.

(* A key names the entire pure check, including its scope and decoder.
   Locations include member identity. None can represent an unreadable input.
   The next check depends on the answer, not on the probe's traversal. *)
Inductive plan :=
| Stop (answer : nat)
| Check (key : nat) (next : option nat -> plan).

Section Import.
  Variable inputs : nat -> list nat.
  Variable decode : nat -> list (option nat) -> option nat.
  Variable cost : nat -> nat.
  Variables prior current : nat -> option nat.
  Variables retained changed : nat -> bool.

  Definition inspect image key := decode key (map image (inputs key)).
  Definition hit key := retained key && forallb (fun x => negb (changed x)) (inputs key).

  (* For a hit the implementation retains the decoded result, not a way
     to read old media. Count only the work of fresh checks. *)
  Fixpoint run (reuse : bool) (p : plan) : nat * nat :=
    match p with
    | Stop answer => (answer, 0)
    | Check key next =>
        if reuse && hit key then run reuse (next (inspect prior key))
        else let '(answer, work) := run reuse (next (inspect current key)) in
             (answer, cost key + work)
    end.

  Hypothesis complete : forall x, changed x = false -> prior x = current x.

  Lemma hit_sound key : hit key = true -> inspect prior key = inspect current key.
  Proof.
    unfold hit, inspect. rewrite andb_true_iff, forallb_forall.
    intros [_ safe]. f_equal. apply map_ext_in. intros x member.
    apply complete. now apply negb_true_iff, safe.
  Qed.

  Theorem same_result_and_no_more_fresh_work p :
    fst (run true p) = fst (run false p) /\ snd (run true p) <= snd (run false p).
  Proof.
    induction p as [answer | key next IH]; simpl; [auto |].
    specialize (IH (inspect current key)).
    destruct (hit key) eqn:H; [rewrite (hit_sound _ H) |];
      destruct (run true (next (inspect current key))),
               (run false (next (inspect current key))); simpl in *; lia.
  Qed.
End Import.

(* Key 0 uses both members. Missing the peer's change can turn a refusal
   into success even if the primary and object address have not changed. *)
Definition mirror_inputs (_ : nat) := [0; 1].
Definition agree (_ : nat) (xs : list (option nat)) :=
  match xs with
  | [Some a; Some b] => if Nat.eqb a b then Some a else None
  | _ => None
  end.
Definition mirror_check := Check 0 (fun reply =>
  Stop (match reply with Some _ => 1 | None => 0 end)).
Definition after_loss (dirty : nat -> bool) :=
  run mirror_inputs agree (fun _ => 2) (fun _ => Some 7)
      (fun x => if Nat.eqb x 1 then None else Some 7) (fun _ => true) dirty.

Example missed_peer_change :
  after_loss (fun _ => false) true mirror_check = (1, 0) /\
  after_loss (fun _ => false) false mirror_check = (0, 2).
Proof. split; reflexivity. Qed.

Example invalidate_peer : after_loss (Nat.eqb 1) true mirror_check = (0, 2).
Proof. reflexivity. Qed.

Print Assumptions same_result_and_no_more_fresh_work.
Print Assumptions missed_peer_change.
Print Assumptions invalidate_peer.

(* A retained Store pair is consumed as a whole. A location names a
   member and one input, including selectors and end-of-stream evidence.
   A read error (None) is an outcome too. A stable input cannot change
   under this claim. A checked input was freshly compared before handoff. *)
Module Handoff.
Definition image := nat -> option nat.
Definition agrees (on : nat -> bool) (old now : image) :=
  forall i, on i = true -> old i = now i.
Definition covered (stable checked : nat -> bool) needed :=
  forallb (fun i => stable i || checked i) needed.

(* Exact for arbitrary independent changes outside both sets. No assumption
   that a generation number identifies a whole Store or either member. *)
Theorem coverage_exact stable checked needed :
  covered stable checked needed = true <->
  forall old now, agrees stable old now -> agrees checked old now ->
    map old needed = map now needed.
Proof.
  unfold covered. rewrite forallb_forall. split.
  - intros all old now S C. apply map_ext_in. intros i I.
    specialize (all i I). apply orb_true_iff in all as [H|H]; auto.
  - intros same i I. destruct (stable i) eqn:S; [reflexivity|].
    destruct (checked i) eqn:C; [reflexivity|].
    pose (old := fun _ : nat => Some 1).
    pose (now := fun j => if i =? j then None else Some 1).
    assert (away : forall p, p i = false -> agrees p old now).
    { intros p miss j hit. unfold old, now. destruct (Nat.eqb_spec i j); congruence. }
    specialize (same old now (away _ S) (away _ C)).
    assert (bad : In None (map now needed)).
    { replace None with (now i) by (unfold now; now rewrite Nat.eqb_refl).
      now apply in_map. }
    rewrite <- same in bad. apply in_map_iff in bad as [j [E _]]. discriminate.
Qed.

(* Compare the fresh guards before using any retained facts. A different
   guard result, including a failed read, follows the original failure path.
   The caller still runs split recovery and every effect separately. *)
Section Open.
Context {State Error : Type}.
Variable replay : list (option nat) -> State + Error.
Variable finish : State -> State + Error.
Definition resume result := match result with
  | inl stores => finish stores
  | inr err => inr err
  end.

Theorem same_continuation stable checked needed old now :
  covered stable checked needed = true ->
  agrees stable old now -> agrees checked old now ->
  resume (replay (map old needed)) = resume (replay (map now needed)).
Proof.
  rewrite coverage_exact. intros all S C. now rewrite (all old now S C).
Qed.
End Open.

(* Slots 0,1 are the two markers, 2,3 the two inventories. Only the
   first inventory is protected. Comparing both markers leaves a hole. *)
Example markers_do_not_cover_the_peer :
  covered (Nat.eqb 2) (fun i => i <? 2) [0;1;2;3] = false /\
  covered (Nat.eqb 2) (fun i => negb (i =? 2)) [0;1;2;3] = true.
Proof. split; reflexivity. Qed.
End Handoff.

Print Assumptions Handoff.coverage_exact.
Print Assumptions Handoff.same_continuation.
