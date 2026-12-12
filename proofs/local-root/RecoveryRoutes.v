(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import EcFailureEnvelope DatasetProtection.
Import ListNotations.

(* One selected view, scenario and fixed candidate roster. A row is one
   possible owner and takeover plan, not a live writer grant. The authority
   and funding tests apply to the entire plan, including needed voters. *)
Record route := Route {
  can_take_over : bool;
  funded : bool;
  unreachable : loss
}.
Definition blocked cut r := union_loss cut (unreachable r).
Definition usable cut path r := complete path (blocked cut r).
Definition viable cut common private_path r :=
  can_take_over r && funded r && usable cut common r && usable cut private_path r.
Definition possible cut common private_path :=
  existsb (viable cut common private_path).

(* A summary has one bit per row in the same order. Intersect before
   reducing to a single success bit. Neither input path can be empty. *)
Definition summary cut path roster := map (usable cut path) roster.
Theorem join_summaries cut left right roster :
  left <> [] -> right <> [] ->
  summary cut (left ++ right) roster =
    map (fun p => fst p && snd p)
        (combine (summary cut left roster) (summary cut right roster)).
Proof.
  intros L R. unfold summary. induction roster as [|r rest IH]; [reflexivity|].
  simpl. rewrite IH. f_equal. unfold usable, complete.
  rewrite forallb_app. destruct left, right; try contradiction; reflexivity.
Qed.

Lemma accessible_survives cut r path :
  usable cut path r = true -> complete path cut = true.
Proof.
  unfold usable, complete. rewrite !andb_true_iff, !forallb_forall.
  intros [N H]. split; [exact N|]. intros d D. specialize (H d D).
  unfold survives in *. rewrite andb_true_iff in H |- *.
  destruct H as [K R]. split; [exact K|].
  eapply larger_loss_covers_subsets_for_shard_count; [|exact R].
  unfold covers_on, blocked, union_loss. apply forallb_forall.
  intros t _. destruct (cut (member t)); reflexivity.
Qed.

Theorem one_route_for_the_whole_view cut common private_path roster :
  possible cut common private_path roster = true ->
  complete common cut = true /\ complete private_path cut = true /\
  exists r, In r roster /\ can_take_over r = true /\ funded r = true /\
    usable cut common r = true /\ usable cut private_path r = true.
Proof.
  unfold possible. rewrite existsb_exists. intros [r [Member Ok]].
  unfold viable in Ok. rewrite !andb_true_iff in Ok.
  destruct Ok as [[[A F] C] P].
  split; [exact (accessible_survives _ _ _ C)|].
  split; [exact (accessible_survives _ _ _ P)|].
  exists r. auto.
Qed.

(* Sites 0 and 1 retain voter contact but cannot exchange stored bytes.
   Site 2 is lost. Each dependency survives at one eligible candidate. *)
Definition down := by_members [2].
Definition locator := [Dep 1 [Target 0 0; Target 0 2]].
Definition body := [Dep 1 [Target 0 1; Target 0 2]].
Definition apart := [Route true true (by_members [1]); Route true true (by_members [0])].
Example separate_success_is_unsound :
  summary down locator apart = [true; false] /\
  summary down body apart = [false; true] /\
  possible down locator body apart = false.
Proof. repeat split; reflexivity. Qed.

Example restoring_a_route_still_needs_replay_room :
  possible down locator body [Route true false (by_members [])] = false /\
  possible down locator body [Route true true (by_members [])] = true.
Proof. split; reflexivity. Qed.

Print Assumptions join_summaries.
Print Assumptions one_route_for_the_whole_view.
