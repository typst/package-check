# sixth

Can read excluded file directly.
```typc
let data = json("docs/empty.json")
assert(data == (:))
```

Can read file through path type.
```typc
import "@local/tenth:0.1.0"
let str = tenth.read-file(path("docs/empty.json"))
assert(str.trim() == "{}")
```

Can't read file through string from package root.
```typc
import "@local/tenth:0.1.0"
let str = tenth.read-file("docs/empty.json")
```
