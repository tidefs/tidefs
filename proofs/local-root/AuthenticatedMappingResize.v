(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

Section Resize.
  Context {Byte : Type}.
  Variable zero : Byte.

  (* A selected file points to a persistent mapping. None in that mapping
     is an authenticated hole. An I/O or authentication failure is outside
     this model and must not be interpreted as None. *)
  Record image := Image {
    size : nat;
    mapped : nat -> option Byte;
  }.

  Definition read_byte (file : image) at_byte :=
    if at_byte <? size file then
      Some (match mapped file at_byte with Some b => b | None => zero end)
    else None.

  (* Replacing a boundary chunk and unlinking the discarded suffix must
     have the same effect as removing these byte mappings, not merely
     lowering the visible EOF. Growth changes the size, not that set. *)
  Definition clip (file : image) eof :=
    Image eof (fun at_byte => if at_byte <? eof then mapped file at_byte else None).
  Definition extend (file : image) eof := Image eof (mapped file).

  Theorem shrink_keeps_exact_visible_prefix file eof at_byte :
    at_byte < eof -> eof <= size file ->
    read_byte (clip file eof) at_byte = read_byte file at_byte.
  Proof.
    intros Inside Shrink. unfold read_byte, clip. cbn [size mapped].
    assert ((at_byte <? eof) = true) as Kept by now apply Nat.ltb_lt.
    assert ((at_byte <? size file) = true) as WasVisible by (apply Nat.ltb_lt; lia).
    now rewrite Kept, WasVisible.
  Qed.

  Theorem shrink_then_regrow_reads_zero_after_the_cut file cut new_size at_byte :
    cut <= at_byte < new_size ->
    read_byte (extend (clip file cut) new_size) at_byte = Some zero.
  Proof.
    intros [Discarded Inside]. unfold read_byte, extend, clip. cbn [size mapped].
    apply Nat.ltb_ge in Discarded. apply Nat.ltb_lt in Inside.
    now rewrite Inside, Discarded.
  Qed.

  (* The live and snapshot slots select independent immutable images.
     Finishing a replacement changes the live slot, never the snapshot. *)
  Record views := Views { live : image; snapshot : image }.
  Definition select_live (cut : bool) (prior : views) (next : image) :=
    if cut then Views next (snapshot prior) else prior.

  Theorem unselected_clip_keeps_the_old_live_image prior cut :
    live (select_live false prior (clip (live prior) cut)) = live prior.
  Proof. reflexivity. Qed.

  Theorem regrown_live_file_reads_zero_while_snapshot_is_unchanged
      prior cut new_size at_byte :
    cut <= at_byte < new_size ->
    let shrunk := select_live true prior (clip (live prior) cut) in
    let regrown := select_live true shrunk (extend (live shrunk) new_size) in
    read_byte (live regrown) at_byte = Some zero /\
    read_byte (snapshot regrown) at_byte = read_byte (snapshot prior) at_byte.
  Proof.
    cbn [select_live]. intros Inside.
    split; [now apply shrink_then_regrow_reads_zero_after_the_cut | reflexivity].
  Qed.

  Example eof_only_is_not_a_valid_shrink (old_byte : Byte) :
    let old := Image 8 (fun _ => Some old_byte) in
    read_byte (extend (extend old 3) 8) 5 = Some old_byte.
  Proof. reflexivity. Qed.

  Example regrow_clears_the_live_tail_not_the_snapshot (old_byte : Byte) :
    let old := Image 8 (fun _ => Some old_byte) in
    let shrunk := select_live true (Views old old) (clip old 3) in
    let grown := select_live true shrunk (extend (live shrunk) 8) in
    read_byte (live grown) 2 = Some old_byte /\
    read_byte (live grown) 5 = Some zero /\
    read_byte (snapshot grown) 5 = Some old_byte.
  Proof. repeat split; reflexivity. Qed.
End Resize.

(* Only a chunk strictly straddling a size cut has both retained and
   discarded bytes. Prefix chunks can stay immutable and full suffix
   chunks can be removed from the selected tree without reading payload. *)
Definition straddles width cut chunk := chunk * width < cut < S chunk * width.

Theorem at_most_one_chunk_straddles width cut first second :
  straddles width cut first -> straddles width cut second -> first = second.
Proof. unfold straddles. intros. nia. Qed.

Theorem aligned_cut_needs_no_boundary_rewrite width ordinal chunk :
  ~ straddles width (ordinal * width) chunk.
Proof.
  unfold straddles. intros [After Before].
  destruct (Nat.le_gt_cases ordinal chunk) as [Le | Gt].
  - pose proof (Nat.mul_le_mono_r _ _ width Le). lia.
  - assert (S chunk <= ordinal) as Le by lia.
    pose proof (Nat.mul_le_mono_r _ _ width Le). lia.
Qed.
