(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The owner holds the current authority. Each manifest edge has either
   an exact witness (cost zero) or a strict check that costs one ticket.
   Envelopes, catalog visits and media sizes are independently bounded.
   This model does not certify the witness or prove time and I/O bounds. *)
Fixpoint spend (tickets : nat) (misses : list bool) : option nat :=
  match misses with
  | [] => Some tickets
  | false :: rest => spend tickets rest
  | true :: rest => match tickets with
                    | 0 => None
                    | S remaining => spend remaining rest
                    end
  end.

Definition select (hard scoped : bool) (tickets : nat) (misses : list bool) :=
  if hard || negb scoped then true else
  match spend tickets misses with Some _ => true | None => false end.

Lemma spend_exact tickets misses left :
  spend tickets misses = Some left ->
  length (filter (fun x => x) misses) + left = tickets.
Proof.
  revert tickets. induction misses as [|[|] rest IH]; intros tickets H; simpl in *.
  - now injection H as <-.
  - destruct tickets; [discriminate|]. apply IH in H. lia.
  - now apply IH in H.
Qed.

Theorem soft_selected_only_after_full_check tickets misses :
  select false true tickets misses = true ->
  length (filter (fun x => x) misses) <= tickets.
Proof.
  unfold select. simpl. destruct (spend tickets misses) eqn:H; [|discriminate].
  intros _. apply spend_exact in H. lia.
Qed.

Definition handoff (selected : bool) (debt : list nat) := if selected then [] else debt.
Theorem incomplete_soft_leaves_debt tickets misses (debt : list nat) :
  spend tickets misses = None -> handoff (select false true tickets misses) debt = debt.
Proof. unfold select, handoff. now intros ->. Qed.

Theorem hard_pressure_ignores_soft_limit scoped tickets misses :
  select true scoped tickets misses = true.
Proof. reflexivity. Qed.

Print Assumptions soft_selected_only_after_full_check.
Print Assumptions incomplete_soft_leaves_debt.
Print Assumptions hard_pressure_ignores_soft_limit.

(* A retry counter schedules only bounded foreground work. Skipping and
   deferring both retain the same selected debt; idle is not gated here.
   A completed walk only admits the existing strict retirement path. *)
Definition should_walk (bounded : bool) (wait : nat) :=
  negb bounded || (wait =? 0).

Definition next_wait (bounded complete : bool) (wait spacing : nat) :=
  if bounded then
    match wait with
    | 0 => if complete then 0 else spacing
    | S remaining => remaining
    end
  else wait.

Theorem retry_skip_keeps_debt wait complete debt :
  0 < wait -> handoff (should_walk true wait && complete) debt = debt.
Proof. destruct wait; [lia|reflexivity]. Qed.

Theorem retry_does_not_skip_unbounded wait : should_walk false wait = true.
Proof. reflexivity. Qed.

Theorem retry_reads_again_after_skips wait spacing complete :
  Nat.iter wait (fun n => next_wait true complete n spacing) wait = 0.
Proof.
  induction wait as [|wait IH]; [reflexivity|].
  rewrite Nat.iter_succ_r. exact IH.
Qed.

Print Assumptions retry_skip_keeps_debt.
Print Assumptions retry_does_not_skip_unbounded.
Print Assumptions retry_reads_again_after_skips.

(* One idle slice may read the next inline envelope without the owner. It
   changes the protection cursor only, never the selected debt or root. *)
Definition admit_idle_envelope (generation cursor superblock manifest authenticated : bool) :=
  generation && cursor && superblock && manifest && authenticated.

Theorem idle_envelope_refuses_stale_or_unverified generation cursor superblock manifest authenticated :
  generation = false \/ cursor = false \/ superblock = false \/ manifest = false \/ authenticated = false ->
  admit_idle_envelope generation cursor superblock manifest authenticated = false.
Proof. destruct generation, cursor, superblock, manifest, authenticated; cbn; intuition discriminate. Qed.

Definition finish_idle_envelope {A : Type} (admitted : bool) (old next : A) (debt : list nat) :=
  (if admitted then next else old, debt).

Theorem idle_envelope_keeps_debt {A : Type} admitted (old next : A) debt :
  snd (finish_idle_envelope admitted old next debt) = debt.
Proof. reflexivity. Qed.

Theorem stale_idle_envelope_cannot_advance {A : Type} generation cursor superblock manifest authenticated
    (old next : A) debt :
  generation = false \/ cursor = false \/ superblock = false \/ manifest = false \/ authenticated = false ->
  finish_idle_envelope (admit_idle_envelope generation cursor superblock manifest authenticated) old next debt = (old, debt).
Proof. intro Stale. now rewrite (idle_envelope_refuses_stale_or_unverified _ _ _ _ _ Stale). Qed.

Definition admit_attached_idle_envelope attached writable same_cursor exact :=
  attached && writable && same_cursor && exact.

Theorem replaced_or_readonly_attachment_cannot_advance {A : Type}
    attached writable same_cursor exact (old next : A) debt :
  attached = false \/ writable = false \/ same_cursor = false ->
  finish_idle_envelope (admit_attached_idle_envelope attached writable same_cursor exact) old next debt = (old, debt).
Proof. destruct attached, writable, same_cursor, exact; cbn; intuition discriminate. Qed.

(* Same-turn handoff is an admission to the existing strict retirement path,
   not a proof of absence or an unconditional removal from the queue. *)
Definition same_idle_turn scheduled singleton exact complete room checkpoint_due :=
  scheduled && singleton && exact && complete && room && negb checkpoint_due.

Theorem same_idle_turn_requires_complete_current_protection
    scheduled singleton exact complete room checkpoint_due :
  same_idle_turn scheduled singleton exact complete room checkpoint_due = true ->
  exact = true /\ complete = true /\ room = true /\ checkpoint_due = false.
Proof. destruct scheduled, singleton, exact, complete, room, checkpoint_due; cbn; intuition discriminate. Qed.

Theorem same_idle_turn_keeps_debt_without_strict_retirement
    scheduled singleton exact complete room checkpoint_due debt :
  handoff (same_idle_turn scheduled singleton exact complete room checkpoint_due && false) debt = debt.
Proof. now rewrite andb_false_r. Qed.

(* One verified result is scratch owned by the worker, not a publication
   ticket. A busy borrow retains it without changing the engine or debt. *)
Definition retry_idle_envelope {A : Type} (owner current : bool)
    (pending : option A) (old : A) (debt : list nat) :=
  if owner then
    (None, (if current then match pending with Some next => next | None => old end else old, debt))
  else (pending, (old, debt)).

Theorem busy_idle_envelope_keeps_result_and_debt {A : Type} current pending (old : A) debt :
  retry_idle_envelope false current pending old debt = (pending, (old, debt)).
Proof. reflexivity. Qed.

Theorem stale_idle_envelope_retry_drops_only_scratch {A : Type} pending (old : A) debt :
  retry_idle_envelope true false pending old debt = (None, (old, debt)).
Proof. reflexivity. Qed.
