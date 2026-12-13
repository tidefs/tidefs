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
