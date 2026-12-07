(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Run only on an exclusively owned, initially empty scratch directory. Model
   keys are small ordinals, not OS inode numbers; bind the latter at open. *)
open Oracle
module U = Unix
exception Mismatch of string
let fail fmt = Printf.ksprintf (fun s -> raise (Mismatch s)) fmt

let run root =
  if Array.length (Sys.readdir root) <> 0 then failwith "scratch directory is not empty";
  let path k = Filename.concat root (Printf.sprintf "link-%02d" k) in
  let create k = U.openfile (path k) [U.O_CREAT; U.O_EXCL; U.O_RDWR] 0o600 in
  let with_file k body =
    let fd = create k in Fun.protect ~finally:(fun () -> U.close fd) (fun () -> body fd) in
  with_file 1 (fun a -> with_file 0 (fun b ->
    let fds = [|b; a|] in
    let identity st = (st.U.LargeFile.st_dev, st.U.LargeFile.st_ino) in
    let ids = Array.map (fun fd -> identity (U.LargeFile.fstat fd)) fds in
    if ids.(0) = ids.(1) then fail "distinct created files returned one identity";
    let d = ref [(1,1); (0,0)] in
    let inspect label i count st =
      if identity st <> ids.(i) then fail "%s: wrong inode" label;
      if st.U.LargeFile.st_nlink <> count then
        fail "%s: expected nlink %d, observed %d" label count st.U.LargeFile.st_nlink in
    let observe () =
      Array.iteri (fun i fd -> inspect (Printf.sprintf "fd %d" i) i (links i !d)
        (U.LargeFile.fstat fd)) fds;
      for k = 0 to 20 do
        let actual = try Some (U.LargeFile.lstat (path k)) with U.Unix_error (U.ENOENT,_,_) -> None in
        match by_name !d k, actual with
        | None, None -> ()
        | Some (i,n), Some st -> inspect (path k) i n st
        | _ -> fail "%s: unexpected name presence" (path k)
      done in
    let edit e =
      let expected, next = step !d e in
      let actual = try (match e with Link (s,t) -> U.link (path s) (path t)
                                   | Unlink k -> U.unlink (path k)); OK
        with U.Unix_error (U.EEXIST,_,_) -> Exists | U.Unix_error (U.ENOENT,_,_) -> Missing in
      if actual <> expected then fail "wrong errno for namespace edit";
      d := next; observe () in
    observe ();
    for k = 2 to 20 do edit (Link (1,k)) done;
    edit (Link (0,20));   (* occupied by the other inode *)
    for k = 20 downto 1 do edit (Unlink k) done;
    edit (Unlink 1); edit (Link (1,2));
    edit (Link (0,1));   (* reuse the old name; the held fd still identifies a *)
    edit (Unlink 1); edit (Unlink 0)))

let () = try
  if Array.length Sys.argv <> 2 then failwith "usage: observe-links SCRATCH_DIRECTORY";
  run Sys.argv.(1);
  print_endline "generic/002 link-count projection matched through 20 names, last unlink and reuse"
with Mismatch msg -> prerr_endline msg; exit 42
