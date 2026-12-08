(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Pinned generic/023..025: distinct names in existing, unrelated parent
   directories, no inode aliases, and no competing actor. For this shape,
   same-parent and cross-parent operations have the same two-name contract. *)
Inductive kind := Regular | Symlink | EmptyDir | Tree.
Inductive mode := Replace | NoReplace | Exchange.
Inductive refusal := Missing | Exists | IsDir | NotDir | NotEmpty.
Definition binding := option (kind * nat).
Definition names := (binding * binding)%type.

Definition may_replace (src dst : kind) : option refusal :=
  match src, dst with
  | (EmptyDir | Tree), (Regular | Symlink) => Some NotDir
  | (Regular | Symlink), (EmptyDir | Tree) => Some IsDir
  | (EmptyDir | Tree), Tree => Some NotEmpty
  | _, _ => None
  end.

Definition reject flags (before : names) : option refusal :=
  match before with
  | (None, _) => Some Missing
  | (Some _, None) => match flags with Exchange => Some Missing | _ => None end
  | (Some (src, _), Some (dst, _)) => match flags with
      | NoReplace => Some Exists | Exchange => None | Replace => may_replace src dst end
  end.

Definition step flags (before : names) : option refusal * names :=
  match reject flags before with
  | Some why => (Some why, before)
  | None => let '(src, dst) := before in
      (None, match flags with Exchange => (dst, src) | _ => (None, src) end)
  end.

Theorem refusal_unchanged flags before why after :
  step flags before = (Some why, after) -> after = before.
Proof. unfold step; destruct (reject flags before), before; congruence. Qed.

Theorem move_retains_source flags before after : flags <> Exchange ->
  step flags before = (None, after) -> after = (None, fst before).
Proof. intros M; unfold step; destruct (reject flags before), before, flags; cbn; congruence. Qed.

Theorem noreplace_existing src dst :
  step NoReplace (Some src, Some dst) = (Some Exists, (Some src, Some dst)).
Proof. now destruct src, dst. Qed.

Theorem exchange_exact src dst :
  step Exchange (Some src, Some dst) = (None, (Some dst, Some src)).
Proof. now destruct src, dst. Qed.

Corollary exchange_is_involution src dst :
  step Exchange (snd (step Exchange (Some src, Some dst))) = (None, (Some src, Some dst)).
Proof. rewrite exchange_exact; cbn [snd]; apply exchange_exact. Qed.

Definition kinds := [None; Some Regular; Some Symlink; Some EmptyDir; Some Tree].
Definition bind (number : nat) (k : option kind) := option_map (fun t => (t, number)) k.
Definition fixtures := flat_map (fun src => map (fun dst => (bind 1 src, bind 2 dst)) kinds) kinds.
Definition schedule := flat_map (fun cross => map (fun pair => (cross, pair)) fixtures) [false; true].
Lemma cases_per_flag : length schedule = 50.
Proof. reflexivity. Qed.

(* generic/035 holds the distinct target without other links. A live
   descriptor still denotes that identity after the name has moved away. *)
From Stdlib Require Import PeanoNat Bool.
Definition names_inode (id : nat) (b : binding) :=
  match b with Some (_, ino) => id =? ino | None => false end.
Definition links_in_fixture (k : kind) (id : nat) (ns : names) :=
  if names_inode id (fst ns) || names_inode id (snd ns) then
    match k with EmptyDir | Tree => 2 | _ => 1 end
  else 0.

Theorem overwritten_target_unlinked k src dst :
  (k = Regular \/ k = EmptyDir) -> src <> dst ->
  let after := snd (step Replace (Some (k, src), Some (k, dst))) in
  after = (None, Some (k, src)) /\ links_in_fixture k dst after = 0.
Proof.
  intros [-> | ->] H; cbn [step reject may_replace fst snd]; split; try reflexivity;
    unfold links_in_fixture, names_inode; cbn [fst snd orb];
    now rewrite (proj2 (Nat.eqb_neq dst src)).
Qed.

Definition accepts_held_replace src dst source_gone named held links : bool :=
  source_gone && (src =? named) && (dst =? held) && (links =? 0).

Theorem accepts_held_replace_exact src dst source_gone named held links :
  accepts_held_replace src dst source_gone named held links = true <->
  source_gone = true /\ named = src /\ held = dst /\ links = 0.
Proof. unfold accepts_held_replace; rewrite !andb_true_iff, !Nat.eqb_eq; intuition congruence. Qed.

(* generic/078: unrelated parents, no aliases or competing actor, and
   a privileged caller. VFS lookups and type checks can fail before the
   filesystem handles the flag. ext4 and TideFS FUSE model distinct paths. *)
Inductive whiteout_result := WhiteoutDone | WhiteoutRefused (why : refusal) | FlagUnsupported.
Inductive whiteout_source := Kept (original : binding) | WhiteoutMarker.
Definition whiteout_step supported (before : names) : whiteout_result * (whiteout_source * binding) :=
  let original := (Kept (fst before), snd before) in
  match reject Replace before with
  | Some NotEmpty => if supported : bool then (WhiteoutRefused NotEmpty, original)
                     else (FlagUnsupported, original)
  | Some other => (WhiteoutRefused other, original)
  | None => if supported : bool then (WhiteoutDone, (WhiteoutMarker, fst before))
            else (FlagUnsupported, original)
  end.

Theorem unsupported_whiteout_preserves_both before :
  fst (whiteout_step false before) <> WhiteoutDone /\
  snd (whiteout_step false before) = (Kept (fst before), snd before).
Proof. unfold whiteout_step; destruct (reject Replace before) as [[]|]; simpl; split; congruence. Qed.

Theorem whiteout_refusal_preserves_both supported before result after :
  whiteout_step supported before = (result, after) -> result <> WhiteoutDone ->
  after = (Kept (fst before), snd before).
Proof.
  unfold whiteout_step. destruct supported, (reject Replace before) as [[]|];
    intros H R; inversion H; congruence.
Qed.

Theorem whiteout_moves_source_to_target supported before after :
  whiteout_step supported before = (WhiteoutDone, after) ->
  supported = true /\ after = (WhiteoutMarker, fst before) /\ fst before <> None.
Proof.
  unfold whiteout_step. destruct supported, (reject Replace before) as [[]|] eqn:E;
    intro H; try discriminate. inversion H. split; [reflexivity|]. split; [reflexivity|].
  destruct before as [[src|] dst]; [discriminate|discriminate E].
Qed.
