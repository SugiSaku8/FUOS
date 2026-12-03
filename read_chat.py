import json
import os

file_path = "/Users/sugisaku/Developer/FUOS/chat-export-1796284324862.json"

# ファイルサイズ確認
file_size = os.path.getsize(file_path)
print(f"File size: {file_size:,} bytes ({file_size / 1024 / 1024:.2f} MB)")

# JSON として読み込み
with open(file_path, 'r', encoding='utf-8') as f:
    data = json.load(f)
    
print(f"Type: {type(data)}")
if isinstance(data, list):
    print(f"Number of messages: {len(data)}")
    
    # タイトルやメタデータを探す
    for i, msg in enumerate(data[:10]):
        print(f"\n--- Message {i} ---")
        print(json.dumps(msg, indent=2, ensure_ascii=False)[:1000])

# "黒潮駿河湾流入生成"に関連するメッセージを探す
print("\n\n=== Searching for relevant messages ===")
for i, msg in enumerate(data):
    content = json.dumps(msg, ensure_ascii=False)
    if "黒潮" in content or "駿河湾" in content or "流入" in content or "Kuroshio" in content or "Suruga" in content:
        print(f"\n--- Found at message {i} ---")
        print(json.dumps(msg, indent=2, ensure_ascii=False)[:2000])
