(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List String.
Import ListNotations.
Local Open Scope string_scope.

(* Rust formats each u64 as exactly sixteen lowercase ASCII hex bytes.
   Model the literal components and the cursor separately: the formatter's
   digit convention is a premise, not a proof of Rust's std library. *)
Definition hex16 (name : string) := String.length name = 16.
Definition prefix := "tidefs.local-filesystem.v1.content".
Definition parent_prefix := prefix ++ "/".
Definition version_prefix := "/v".
Definition leaf_prefix := "/chunk/".
Definition flat_parent inode version :=
  parent_prefix ++ inode ++ version_prefix ++ version.
Definition flat_leaf inode version chunk :=
  flat_parent inode version ++ leaf_prefix ++ chunk.

Definition parent_capacity := String.length prefix + 1 + 16 + 2 + 16.
Definition leaf_capacity := parent_capacity + 7 + 16.
Definition manifest_parts inode version := [parent_prefix; inode; version_prefix; version].
Definition chunk_parts inode version chunk := List.app (manifest_parts inode version) [leaf_prefix; chunk].

Fixpoint format_parts (parts : list string) : string :=
  match parts with [] => EmptyString | field :: rest => field ++ format_parts rest end.

(* A cursor appends each part; a write fails if it would step past the end. *)
Fixpoint emit (capacity : nat) (parts : list string) : option string :=
  match parts with
  | [] => Some EmptyString
  | field :: rest =>
      if Nat.leb (String.length field) capacity then
        option_map (String.append field) (emit (capacity - String.length field) rest)
      else None
  end.

Lemma append_width left right :
  String.length (left ++ right) = String.length left + String.length right.
Proof. induction left; simpl; congruence. Qed.

Lemma append_right_empty name : name ++ EmptyString = name.
Proof. induction name; simpl; congruence. Qed.

Lemma append_group left middle right :
  (left ++ middle) ++ right = left ++ (middle ++ right).
Proof. induction left; simpl; congruence. Qed.

Lemma fits_writes_exactly capacity parts :
  String.length (format_parts parts) <= capacity ->
  emit capacity parts = Some (format_parts parts).
Proof.
  revert capacity.
  induction parts as [|field rest IH]; intros capacity fits; simpl in *; [reflexivity|].
  rewrite append_width in fits.
  assert (le : String.length field <= capacity) by lia.
  rewrite (proj2 (Nat.leb_le _ _) le).
  assert (rest_fits : String.length (format_parts rest) <= capacity - String.length field) by lia.
  now rewrite (IH _ rest_fits).
Qed.

Lemma manifest_exact inode version :
  format_parts (manifest_parts inode version) = flat_parent inode version.
Proof. unfold manifest_parts, flat_parent; simpl. now rewrite append_right_empty. Qed.

Lemma chunk_exact inode version chunk :
  format_parts (chunk_parts inode version chunk) = flat_leaf inode version chunk.
Proof.
  unfold chunk_parts, manifest_parts, flat_leaf, flat_parent; cbn [List.app format_parts].
  rewrite append_right_empty. now repeat rewrite append_group.
Qed.

Theorem manifest_fills_buffer inode version :
  hex16 inode -> hex16 version ->
  String.length (flat_parent inode version) = parent_capacity /\
  emit parent_capacity (manifest_parts inode version) = Some (flat_parent inode version).
Proof.
  intros Hi Hv. unfold hex16 in *. assert (size : String.length (flat_parent inode version) = parent_capacity).
  { unfold flat_parent, parent_capacity, parent_prefix, version_prefix; repeat rewrite append_width; cbn; lia. }
  split; [exact size|].
  rewrite <- manifest_exact at 1. apply fits_writes_exactly. rewrite manifest_exact, size. lia.
Qed.

Theorem chunk_fills_buffer inode version chunk :
  hex16 inode -> hex16 version -> hex16 chunk ->
  String.length (flat_leaf inode version chunk) = leaf_capacity /\
  emit leaf_capacity (chunk_parts inode version chunk) = Some (flat_leaf inode version chunk).
Proof.
  intros Hi Hv Hc. pose proof (proj1 (manifest_fills_buffer inode version Hi Hv)) as parent_size.
  unfold hex16 in Hc. assert (size : String.length (flat_leaf inode version chunk) = leaf_capacity).
  { unfold flat_leaf, leaf_capacity. repeat rewrite append_width. now rewrite parent_size, Hc. }
  split; [exact size|].
  rewrite <- chunk_exact at 1. apply fits_writes_exactly. rewrite chunk_exact, size. lia.
Qed.

Theorem occupied_key_decision_unchanged {Key Dataset : Type}
    (derive : string -> Key) (scope : Dataset -> Key -> Key) (occupied : Key -> bool)
    dataset inode version chunk :
  hex16 inode -> hex16 version -> hex16 chunk ->
  option_map (fun name => occupied (scope dataset (derive name)))
      (emit leaf_capacity (chunk_parts inode version chunk)) =
  Some (occupied (scope dataset (derive (flat_leaf inode version chunk)))).
Proof. intros Hi Hv Hc. now rewrite (proj2 (chunk_fills_buffer inode version chunk Hi Hv Hc)). Qed.

Print Assumptions manifest_fills_buffer.
Print Assumptions chunk_fills_buffer.
Print Assumptions occupied_key_decision_unchanged.

(* The fixed hex fields are written from right to left. At the Rust boundary,
   masking by 15 is mod 16 and shifting a u64 right by four is div 16.
   LowerHex for a u64 with width 16 follows the left-to-right spelling below. *)
From Stdlib Require Import Ascii.
Definition hex_digit (n : nat) : ascii :=
  nth (n mod 16) (list_ascii_of_string "0123456789abcdef") "0"%char.

Fixpoint lower_hex (width n : nat) : list ascii :=
  match width with
  | 0 => []
  | S k => List.app (lower_hex k (n / 16)) [hex_digit n]
  end.

Fixpoint store_from_right (width n : nat) (suffix : list ascii) : list ascii :=
  match width with
  | 0 => suffix
  | S k => store_from_right k (n / 16) (hex_digit n :: suffix)
  end.

Lemma store_from_right_exact width n suffix :
  store_from_right width n suffix = List.app (lower_hex width n) suffix.
Proof.
  revert n suffix. induction width as [|k IH]; intros n suffix; cbn [store_from_right lower_hex].
  - reflexivity.
  - rewrite IH, <- app_assoc. reflexivity.
Qed.

Lemma hex_width width n : List.length (lower_hex width n) = width.
Proof.
  revert n. induction width as [|k IH]; intros n; cbn [lower_hex].
  - reflexivity.
  - rewrite length_app, IH. simpl. lia.
Qed.

Theorem fixed_hex16_matches_lower_hex n :
  store_from_right 16 n [] = lower_hex 16 n /\
  List.length (store_from_right 16 n []) = 16.
Proof. rewrite store_from_right_exact, app_nil_r. now rewrite hex_width. Qed.

Definition fixed_field n := string_of_list_ascii (store_from_right 16 n []).
Definition legacy_field n := string_of_list_ascii (lower_hex 16 n).

Theorem fixed_content_names_preserve_both_key_inputs i v c :
  flat_parent (fixed_field i) (fixed_field v) =
    flat_parent (legacy_field i) (legacy_field v) /\
  flat_leaf (fixed_field i) (fixed_field v) (fixed_field c) =
    flat_leaf (legacy_field i) (legacy_field v) (legacy_field c).
Proof. unfold fixed_field, legacy_field. now rewrite !(proj1 (fixed_hex16_matches_lower_hex _)). Qed.

Print Assumptions fixed_hex16_matches_lower_hex.
Print Assumptions fixed_content_names_preserve_both_key_inputs.
