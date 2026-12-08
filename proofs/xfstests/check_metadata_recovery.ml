(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Metadata_recovery

let numbers line =
  String.split_on_char ' ' line |> List.filter (( <> ) "") |> List.map int_of_string

let records n = List.init n (fun _ -> numbers (read_line ()))
let count () =
  let n = int_of_string (read_line ()) in
  if n < 0 || n > 100000 then invalid_arg "record count";
  n

let () =
  let ok =
    match Array.to_list Sys.argv with
    | [_] ->
        let manifest = List.init 100 Fun.id in
        let acl = access_acls 65534 in
        assert (accept_hundred true manifest);
        assert (not (accept_hundred true (99 :: List.tl manifest)));
        assert (not (accept_hundred false manifest));
        assert (accept_acls 65534 acl acl);
        assert (not (accept_acls 65533 acl acl));
        assert (not (accept_acls 65534 acl (List.rev acl)));
        assert (accept_listing true [[0;2;97]; [1;2;98]] [[0;2;97]; [1;2;98]]);
        assert (not (accept_listing true [[0;2;97]; [1;2;98]] [[0;2;97]; [1;2;99]]));
        assert (not (accept_listing false [] []));
        assert (not (accept_empty_cleanup true [[0;2;97]]));
        let xattrs = [[1; 438]; inherited_copy_acl 65534 6 6 2; [1; 2; 3]] in
        assert (zero_truncate_accepts 0 xattrs xattrs xattrs);
        assert (not (zero_truncate_accepts 1 xattrs xattrs xattrs));
        assert (not (zero_truncate_accepts 0 xattrs [[1; 438]; []; [1; 2; 3]] xattrs));
        assert (not (zero_truncate_accepts 0 xattrs xattrs [[1; 438]; List.nth xattrs 1; []]));
        print_endline "metadata recovery: rejected missing names, mismatched ACLs, incomplete listings and residue";
        true
    | [_; "hundred"] -> accept_hundred true (numbers (read_line ()))
    | [_; "acls"; qualifier] ->
        let before = records 8 in
        let after = records 8 in
        accept_acls (int_of_string qualifier) before after
    | [_; "listing"] ->
        let before = records (count ()) in
        let after = records (count ()) in
        accept_listing true before after
    | [_; "copy-acl"; qualifier; directory] ->
        let qualifier = int_of_string qualifier in
        let dir = bool_of_string directory in
        let owner, group, other = if dir then 7, 7, 1 else 6, 6, 2 in
        let access = numbers (read_line ()) in
        let defaults = numbers (read_line ()) in
        access = inherited_copy_acl qualifier owner group other &&
        defaults = copy_default_acl qualifier dir
    | [_; "zero-truncate"; eof] ->
        let initial = records 3 in
        let live = records 3 in
        let recovered = records 3 in
        zero_truncate_accepts (int_of_string eof) initial live recovered
    | [_; "cleanup"] -> accept_empty_cleanup true (records (count ()))
    | _ -> invalid_arg "metadata recovery observation mode"
  in
  match input_line stdin with
  | exception End_of_file -> if not ok then exit 1
  | _ -> failwith "extra metadata records"
