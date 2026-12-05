(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Numbers.DecimalString NArith.NArith Lists.List.
Require Import FileKey.
Local Open Scope string_scope.
Fixpoint byte_list (bs : list N) := match bs with
  | nil => "" | cons x xs => NilZero.string_of_uint (N.to_uint x) ++
    match xs with nil => "" | _ => ", " ++ byte_list xs end end.
Definition object_operand (inode : string) := "ObjectId({
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&[" ++ byte_list file_tag ++ "]);
        bytes[8..].copy_from_slice(&" ++ inode ++ ".get().to_le_bytes());
        bytes
    })".
Definition expr := build object_operand "id" "inode" "revision.get()" "kind" "ordinal as u64".
Definition render_key := match expr with Key d o v k a => "FrameKey {
    dataset: " ++ d ++ ",
    object: " ++ o ++ ",
    version: " ++ v ++ ",
    kind: " ++ k ++ ",
    ordinal: " ++ a ++ ",
}" end.
Set Printing Width 2000.
Redirect "file-key" Eval vm_compute in render_key.
