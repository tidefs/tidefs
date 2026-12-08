(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Rename_oracle
open Unix

external rename_status : string -> string -> int -> int = "tidefs_observe_rename"

external whiteout_device : string -> int = "tidefs_whiteout_device"

let flag = function Replace -> 0 | NoReplace -> 1 | Exchange -> 2
let status = function
  | None -> 0 | Some Missing -> 1 | Some Exists -> 2 | Some IsDir -> 3
  | Some NotDir -> 4 | Some NotEmpty -> 5
let pinned_status mode actual =
  (* The pinned renameat2 helper maps EEXIST to ENOTEMPTY for plain rename. *)
  if mode = Replace && actual = 2 then 5 else actual

let label = function
  | None -> "none" | Some (Regular, _) -> "regu" | Some (Symlink, _) -> "symb"
  | Some (EmptyDir, _) -> "dire" | Some (Tree, _) -> "tree"
let describe cross (src, dst) =
  Printf.sprintf "%s %s/%s -> " (if cross then "crossdir" else "samedir ")
    (label src) (label dst)

let project mode row =
  let outcome = function
    | Some Missing, _ -> "No such file or directory"
    | Some Exists, _ -> "File exists"
    | Some IsDir, _ -> "Is a directory"
    | Some NotDir, _ -> "Not a directory"
    | Some NotEmpty, _ -> "Directory not empty"
    | None, (a, b) -> label a ^ "/" ^ label b ^ "." in
  Printf.printf "QA output created by %s\n" row;
  List.iter (fun (cross, pair) ->
    Printf.printf "%s%s\n" (describe cross pair) (outcome (step mode pair))) schedule

let write path contents =
  let ch = open_out_bin path in
  Fun.protect ~finally:(fun () -> close_out ch) (fun () -> output_string ch contents)
let read path =
  let ch = open_in_bin path in
  Fun.protect ~finally:(fun () -> close_in ch)
    (fun () -> really_input_string ch (in_channel_length ch))
let child path = Filename.concat path "bar"
let tag id = Printf.sprintf "rename identity %d\n" id

let setup path = function
  | None -> ()
  | Some (Regular, id) -> write path (tag id)
  | Some (Symlink, id) -> symlink (tag id) path
  | Some (EmptyDir, _) -> mkdir path 0o700
  | Some (Tree, id) -> mkdir path 0o700; write (child path) (tag id)

let ino s = (s.st_dev, s.st_ino)
let lstat_opt path =
  try Some (lstat path) with Unix_error (ENOENT, _, _) -> None

type image = { kind : kind; object_id : int * int; payload : string;
               child_id : (int * int) option }
let snapshot path =
  Option.map (fun s ->
    let kind, payload, child_id = match s.st_kind with
      | S_REG -> Regular, read path, None
      | S_LNK -> Symlink, readlink path, None
      | S_DIR -> (match Sys.readdir path with
          | [||] -> EmptyDir, "", None
          | [|"bar"|] ->
              let c = lstat (child path) in
              if c.st_kind <> S_REG then failwith ("not a regular child: " ^ path);
              Tree, read (child path), Some (ino c)
          | _ -> failwith ("unexpected directory contents: " ^ path))
      | _ -> failwith ("unexpected file kind: " ^ path) in
    {kind; object_id = ino s; payload; child_id}) (lstat_opt path)

let check_seed expected actual = match expected, actual with
  | None, None -> ()
  | Some (kind, id), Some img when kind = img.kind ->
      let payload = if kind = EmptyDir then "" else tag id in
      if payload <> img.payload then failwith "fixture payload mismatch"
  | _ -> failwith "fixture type mismatch"

let check mode (why, after) real_status want got =
  if pinned_status mode real_status <> status why then
    failwith (Printf.sprintf "syscall status: expected %d, got %d" (status why) real_status);
  if want <> got then (
    let a, b = after in
    failwith ("post-state differs from model: expected " ^ label a ^ "/" ^ label b))

let remove path = function
  | None -> ()
  | Some {kind = Tree; _} -> unlink (child path); rmdir path
  | Some {kind = EmptyDir; _} -> rmdir path
  | Some _ -> unlink path

let case root mode index (cross, ((src, dst) as before)) =
  (* Each case has a private directory. If anything disagrees, retain it
     instead of applying cleanup to a namespace we no longer understand. *)
  let dir = Filename.concat root (Printf.sprintf "rename-%d-%03d" (flag mode) index) in
  mkdir dir 0o700;
  let left = if cross then Filename.concat dir "x" else dir in
  let right = if cross then Filename.concat dir "y" else dir in
  if cross then (mkdir left 0o700; mkdir right 0o700);
  let a = Filename.concat left "src" and b = Filename.concat right "dst" in
  setup a src; setup b dst;
  let a0 = snapshot a and b0 = snapshot b in
  check_seed src a0; check_seed dst b0;
  (match a0, b0 with Some x, Some y when x.object_id = y.object_id ->
    failwith "fixture names alias" | _ -> ());
  let why, (want_a, want_b) as modeled = step mode before in
  let expected = function
    | None -> None | Some (_, 1) -> a0 | Some (_, 2) -> b0
    | Some _ -> failwith "unrecognized model identity" in
  let result = rename_status a b (flag mode) in
  let a1 = snapshot a and b1 = snapshot b in
  check mode modeled result (expected want_a, expected want_b) (a1, b1);
  remove a a1; remove b b1;
  if cross then (rmdir left; rmdir right);
  rmdir dir;
  Option.is_some why

let observe root =
  let accepted = ref 0 and refused = ref 0 in
  List.iter (fun mode -> List.iteri (fun i ((cross, pair) as input) ->
    try if case root mode i input then incr refused else incr accepted
    with ex ->
      Printf.eprintf "rename flag=%d case=%d %s%s\n%!" (flag mode) (i+1)
        (describe cross pair) (Printexc.to_string ex); exit 1) schedule
  ) [Replace; NoReplace; Exchange];
  Printf.printf "rename companion: %d successes, %d unchanged refusals; exact identities and contents\n"
    !accepted !refused

let whiteout_code = function
  | WhiteoutDone -> 0
  | WhiteoutRefused why -> status (Some why)
  | FlagUnsupported -> -22

let whiteout_projection () =
  Printf.printf "QA output created by 078\n";
  List.iter (fun (cross, pair) ->
    Printf.printf "%s" (describe cross pair);
    match whiteout_step true pair with
    | WhiteoutDone, (_, b) -> Printf.printf "char/%s.\n" (label b)
    | WhiteoutRefused Missing, _ -> print_endline "No such file or directory"
    | WhiteoutRefused IsDir, _ -> print_endline "Is a directory"
    | WhiteoutRefused NotDir, _ -> print_endline "Not a directory"
    | WhiteoutRefused NotEmpty, _ -> print_endline "Directory not empty"
    | _ -> failwith "unreachable reference result") schedule

let observe_whiteout root supported =
  let count = ref 0 in
  List.iteri (fun i (cross, ((src, dst) as before)) ->
    let dir = Filename.concat root (Printf.sprintf "whiteout-%02d" i) in
    mkdir dir 0o700;
    let left = if cross then Filename.concat dir "x" else dir in
    let right = if cross then Filename.concat dir "y" else dir in
    if cross then (mkdir left 0o700; mkdir right 0o700);
    let a = Filename.concat left "src" and b = Filename.concat right "dst" in
    setup a src; setup b dst;
    let a0 = snapshot a and b0 = snapshot b in
    check_seed src a0; check_seed dst b0;
    let result, (expected_source, _) = whiteout_step supported before in
    let sys = rename_status a b 4 in
    if sys <> whiteout_code result then
      failwith (Printf.sprintf "%s: syscall result expected %d, got %d" (describe cross before) (whiteout_code result) sys);
    (match expected_source with
    | WhiteoutMarker ->
        let marker = lstat a in
        if marker.st_kind <> S_CHR || whiteout_device a <> 0 || snapshot b <> a0 then
          failwith "missing (0,0) character whiteout or changed destination image";
        Option.iter (fun old -> if old.object_id = ino marker then failwith "whiteout reused live source inode") a0;
        unlink a; remove b a0; incr count
    | Kept _ ->
        if snapshot a <> a0 || snapshot b <> b0 then failwith "refused whiteout changed a name";
        remove a a0; remove b b0);
    if cross then (rmdir left; rmdir right);
    rmdir dir) schedule;
  Printf.printf "078: %d whiteouts, %d unchanged refusals\n" !count (List.length schedule - !count)

let () = match Array.to_list Sys.argv with
  | [_; root] -> observe root
  | [_; "--whiteout"; supported; root] -> observe_whiteout root (bool_of_string supported)
  | [_; "--project"; "078"] -> whiteout_projection ()
  | [_; "--project"; "023"] -> project Replace "023"
  | [_; "--project"; "024"] -> project NoReplace "024"
  | [_; "--project"; "025"] -> project Exchange "025"
  | _ -> Printf.eprintf "usage: observe-rename DIR | --project 023|024|025|078 | --whiteout true|false DIR\n"; exit 2
