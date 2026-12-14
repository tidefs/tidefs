(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.PeanoNat.
Import ListNotations.

(* The private file can receive records before the root count is known.
   Backfilling the count observes exactly the successfully written prefix. *)
Fixpoint count_written {A : Type} (records : list A) (count : nat) : nat :=
  match records with [] => count | _ :: tail => count_written tail (S count) end.

Theorem backfilled_count_matches_records {A : Type} (records : list A) count :
  count_written records count = length records + count.
Proof.
  revert count. induction records as [|record tail IH]; intro count; simpl.
  - reflexivity.
  - rewrite IH, <- Nat.add_succ_r. reflexivity.
Qed.

Definition may_publish (complete released synced vacant : bool) :=
  andb complete (andb released (andb synced vacant)).

Theorem publish_requires_completed_stage complete released synced vacant :
  may_publish complete released synced vacant = true ->
  complete = true /\ released = true /\ synced = true /\ vacant = true.
Proof. destruct complete, released, synced, vacant; cbn; intuition discriminate. Qed.

(* VFSSEND2 uses the same canonical frame sequence for its file and vector
   sinks, including the header and StreamEnd. A failed write is not a stage
   that can be synced and published. *)
Fixpoint write_frames {Byte : Type} (write_ok : list Byte -> bool)
    (frames : list (list Byte)) : option (list Byte) :=
  match frames with
  | [] => Some []
  | frame :: tail =>
      if write_ok frame then option_map (app frame) (write_frames write_ok tail)
      else None
  end.

Theorem completed_file_matches_collected_frames {Byte : Type} write_ok
    (frames : list (list Byte)) bytes :
  write_frames write_ok frames = Some bytes -> bytes = concat frames.
Proof.
  revert bytes. induction frames as [|frame tail IH]; intros bytes H; simpl in *.
  - now injection H.
  - destruct (write_ok frame); try discriminate.
    destruct (write_frames write_ok tail) as [suffix|]; try discriminate.
    injection H as <-. now rewrite (IH suffix eq_refl).
Qed.

(* A checkpoint scans only the frames appended since the previous marker.
   A previous marker itself is part of that suffix, not its own prefix. *)
Section CheckpointPrefix.
  Context {Byte Digest : Type}.
  Variable update : Digest -> list Byte -> Digest.
  Hypothesis update_app : forall digest prefix suffix,
    update (update digest prefix) suffix = update digest (prefix ++ suffix).

  Theorem checkpoint_extends_exact_encoded_prefix initial prefix suffix :
    (length (concat prefix) + length (concat suffix),
     update (update initial (concat prefix)) (concat suffix)) =
    (length (concat (prefix ++ suffix)), update initial (concat (prefix ++ suffix))).
  Proof. now rewrite concat_app, length_app, update_app. Qed.
End CheckpointPrefix.

(* This is source admission, not a Linux mount pin. The local owner checks
   its registered attachment before admitting a file capture. *)
Definition admit_live_capture (closing attached visible : bool) :=
  negb closing && attached && visible.

Theorem live_file_send_requires_visible_attachment closing attached visible :
  admit_live_capture closing attached visible = true ->
  closing = false /\ attached = true /\ visible = true.
Proof. destruct closing, attached, visible; cbn; intuition discriminate. Qed.

Theorem covered_source_cannot_publish_send closing attached complete released synced vacant :
  admit_live_capture closing attached false && may_publish complete released synced vacant = false.
Proof. destruct closing, attached; reflexivity. Qed.

(* Installing the name and confirming its durability are distinct outcomes. *)
Inductive file_result := NotNamed | NamedUnconfirmed | Confirmed.

Definition finish_file (file_synced named directory_synced : bool) :=
  if file_synced && named then
    if directory_synced then Confirmed else NamedUnconfirmed
  else NotNamed.

Theorem confirmed_file_requires_both_barriers file_synced named directory_synced :
  finish_file file_synced named directory_synced = Confirmed ->
  file_synced = true /\ named = true /\ directory_synced = true.
Proof. destruct file_synced, named, directory_synced; cbn; intuition discriminate. Qed.

Theorem failed_parent_sync_does_not_undo_name :
  finish_file true true false = NamedUnconfirmed.
Proof. reflexivity. Qed.
