(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Collapse InsertRange.
Import ListNotations.

(* None is a hole; Some 0 is written data that happens to read as zero. *)
Definition cell := option nat.
Fixpoint interleave (source : list nat) : list cell :=
  match source with [] => [] | x :: rest => None :: Some x :: interleave rest end.

Fixpoint add_holes count position (xs : list cell) :=
  match count with
  | 0 => xs
  | S remaining => add_holes remaining (S position) (insert None (2 * position) 1 xs)
  end.
Fixpoint drop_holes count position (xs : list cell) :=
  match count with
  | 0 => xs
  | S remaining => drop_holes remaining (S position) (cut position 1 xs)
  end.

Lemma insert_at_prefix {A} (hole : A) prefix suffix :
  insert hole (length prefix) 1 (prefix ++ suffix) = prefix ++ hole :: suffix.
Proof.
  unfold insert; rewrite firstn_app, firstn_all, skipn_app, skipn_all, Nat.sub_diag. cbn.
  now rewrite app_nil_r.
Qed.
Lemma cut_at_prefix {A} (removed : A) prefix suffix :
  cut (length prefix) 1 (prefix ++ removed :: suffix) = prefix ++ suffix.
Proof. exact (cut_split prefix [removed] suffix). Qed.

Theorem insert_alternate source position prefix suffix : length prefix = 2 * position ->
  add_holes (length source) position (prefix ++ map Some source ++ suffix) =
  prefix ++ interleave source ++ suffix.
Proof.
  revert position prefix; induction source as [|x rest IH]; intros pos prefix Len;
    [reflexivity|].
  change (add_holes (length rest) (S pos)
    (insert None (2 * pos) 1 (prefix ++ Some x :: map Some rest ++ suffix)) =
    prefix ++ None :: Some x :: interleave rest ++ suffix).
  rewrite <- Len at 1. rewrite insert_at_prefix.
  change (add_holes (length rest) (S pos) (prefix ++ [None; Some x] ++ map Some rest ++ suffix) =
    prefix ++ [None; Some x] ++ interleave rest ++ suffix).
  rewrite !app_assoc with (l := prefix) (m := [None; Some x]).
  apply IH. rewrite length_app; cbn; lia.
Qed.

Theorem collapse_alternate source position prefix suffix : length prefix = position ->
  drop_holes (length source) position (prefix ++ interleave source ++ suffix) =
  prefix ++ map Some source ++ suffix.
Proof.
  revert position prefix; induction source as [|x rest IH]; intros pos prefix Len;
    [reflexivity|].
  change (drop_holes (length rest) (S pos)
    (cut pos 1 (prefix ++ None :: Some x :: interleave rest ++ suffix)) =
    prefix ++ Some x :: map Some rest ++ suffix).
  replace (cut pos 1 (prefix ++ None :: Some x :: interleave rest ++ suffix)) with
    (prefix ++ Some x :: interleave rest ++ suffix) by (rewrite <- Len; symmetry; apply cut_at_prefix).
  change (drop_holes (length rest) (S pos) (prefix ++ [Some x] ++ interleave rest ++ suffix) =
    prefix ++ [Some x] ++ map Some rest ++ suffix).
  rewrite !app_assoc with (l := prefix) (m := [Some x]).
  apply IH. rewrite length_app; cbn; lia.
Qed.

Corollary roundtrip source tail :
  drop_holes (length source) 0 (add_holes (length source) 0 (map Some source ++ tail)) =
  map Some source ++ tail.
Proof.
  pose proof (insert_alternate source 0 [] tail eq_refl) as I.
  pose proof (collapse_alternate source 0 [] tail eq_refl) as D.
  cbn [app] in I, D. now rewrite I.
Qed.

Definition written (c : cell) := match c with Some _ => true | None => false end.
Definition starts (previous current : bool) := if current && negb previous then 1 else 0.
Fixpoint runs_after previous (xs : list cell) :=
  match xs with [] => 0 | x :: rest => starts previous (written x) + runs_after (written x) rest end.
Lemma interleave_runs previous source tail :
  runs_after previous (interleave source ++ tail) =
  length source + runs_after (match source with [] => previous | _ => true end) tail.
Proof.
  revert previous. induction source as [|x rest IH]; intros prev; [reflexivity|].
  change (S (runs_after true (interleave rest ++ tail)) = S (length rest + runs_after true tail)).
  rewrite IH. now destruct rest.
Qed.

Definition acceptable_extents count := (50 <=? count) && (count <=? 53).
Theorem acceptable_extents_exact n : acceptable_extents n = true <-> 50 <= n <= 53.
Proof. unfold acceptable_extents; now rewrite andb_true_iff, !Nat.leb_le. Qed.

(* Refusal is a distinct transition; the model does not make unsupported
   insertion a no-op success or use the following collapse to hide it. *)
Inductive shift := Insert | Collapse.
Definition relocate op offset (xs : list cell) :=
  match op with Insert => insert None offset 1 xs | Collapse => cut offset 1 xs end.
Definition attempt_shift (supported : bool) op offset xs :=
  if supported then (true, relocate op offset xs) else (false, xs).
Theorem refused_is_identity op offset before after :
  attempt_shift false op offset before = (false, after) -> after = before.
Proof. now inversion 1. Qed.

Fixpoint plan (op : shift) count position :=
  match count with
  | 0 => []
  | S remaining => (op, match op with Insert => 2 * position | Collapse => position end) ::
      plan op remaining (S position)
  end.
Definition schedule := plan Insert 50 0 ++ plan Collapse 50 0.
Definition original : list cell := map Some (seq 1 100).
Fixpoint trace xs actions :=
  match actions with
  | [] => []
  | (op, offset) :: rest => let next := relocate op offset xs in next :: trace next rest
  end.
Definition observations := trace original schedule.

Example pinned_middle_layout :
  nth_error observations 49 = Some (interleave (seq 1 50) ++ map Some (seq 51 50)).
Proof. reflexivity. Qed.
Example pinned_middle_has_fifty_logical_runs :
  runs_after false (nth 49 observations []) = 50.
Proof. reflexivity. Qed.
Example pinned_final_exact : nth_error observations 99 = Some original.
Proof. reflexivity. Qed.

Definition readable xs := map (fun c : cell => match c with Some b => b | None => 0 end) xs.
Theorem final_bytes_and_eof unit :
  expand unit (readable (nth 99 observations [])) = expand unit (readable original) /\
  length (expand unit (readable (nth 99 observations []))) = 100 * unit.
Proof.
  change (expand unit (readable original) = expand unit (readable original) /\
    length (expand unit (readable original)) = 100 * unit).
  split; [reflexivity|]. rewrite expand_length. reflexivity.
Qed.

Definition valid_geometry op offset (xs : list cell) :=
  match op with Insert => offset <? length xs | Collapse => S offset <? length xs end.
Fixpoint valid_schedule xs actions :=
  match actions with
  | [] => true
  | (op, offset) :: rest =>
      valid_geometry op offset xs && valid_schedule (relocate op offset xs) rest
  end.
Example every_operation_is_in_range : valid_schedule original schedule = true.
Proof. reflexivity. Qed.
